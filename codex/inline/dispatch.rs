//! Build-only patcher. Keep the upstream event pattern, guard and body byte for byte.
use anyhow::{Result, ensure};
use std::io::{self, Read};
use syn::visit::{self, Visit};
use syn::{Arm, Macro, Pat, Token};

#[derive(Default)]
struct Dispatch {
    filters: Vec<usize>,
    handlers: Vec<usize>,
}

fn document(pat: &Pat) -> Option<usize> {
    if let Pat::Guard(guard) = pat {
        return document(&guard.pat);
    }
    let Pat::Struct(pat) = pat else { return None };
    let path = &pat.path.segments;
    (path.len() == 2 && path[0].ident == "AppEvent" && path[1].ident == "OpenSidebarDocument")
        .then(|| path[0].ident.span().byte_range().start)
}

impl<'ast> Visit<'ast> for Dispatch {
    fn visit_arm(&mut self, arm: &'ast Arm) {
        self.handlers.extend(document(&arm.pat));
        visit::visit_arm(self, arm);
    }

    fn visit_macro(&mut self, mac: &'ast Macro) {
        if mac.path.is_ident("matches")
            && let Ok(Pat::Or(options)) = mac.parse_body_with(|input: syn::parse::ParseStream| {
                input.parse::<syn::Expr>()?;
                input.parse::<Token![,]>()?;
                let pat = Pat::parse_multi_with_leading_vert(input)?;
                input.parse::<Option<Token![,]>>()?;
                Ok(pat)
            })
        {
            self.filters
                .extend(options.cases.iter().filter_map(document));
        }
    }
}

fn patch(mut source: String) -> Result<String> {
    let mut found = Dispatch::default();
    found.visit_file(&syn::parse_file(&source)?);
    ensure!(
        found.filters.len() == 1 && found.handlers.len() == 1,
        "expected one document filter and one handler, found {} and {}",
        found.filters.len(),
        found.handlers.len()
    );
    let mut inserts = [
        (
            found.filters[0],
            "AppEvent::Rdrop(..)\n                    | ",
        ),
        (
            found.handlers[0],
            "AppEvent::RopenFailed(message) => self.chat_widget.add_error_message(message),
            AppEvent::Rdrop(thread, text, result) => {
                tui.rdrop_pending = tui.rdrop_pending.saturating_sub(1);
                self.finish_drop(thread, text, result);
            }
            ",
        ),
    ];
    inserts.sort_by_key(|(pos, _)| std::cmp::Reverse(*pos));
    for (pos, text) in inserts {
        source.insert_str(pos, text);
    }
    Ok(source)
}

fn main() -> Result<()> {
    let mut source = String::new();
    io::stdin().read_to_string(&mut source)?;
    print!("{}", patch(source)?);
    Ok(())
}

#[test]
fn preserves_fields_guards_and_unicode() {
    for fields in [
        "backend_id, source, link",
        "fallback_for,\n source, focused_thread, ..",
    ] {
        let arm =
            format!("AppEvent :: OpenSidebarDocument {{ {fields} }} if valid() => {{ open() }}");
        let source = format!(
            "fn f() {{
            // 한글 AppEvent::OpenSidebarDocument {{ fake }}
            let _ = matches!(&e, Other | AppEvent::OpenSidebarDocument{{..}},);
            match e {{ {arm} }}
        }}"
        );
        let result = patch(source.clone()).unwrap();
        assert!(result.contains(&arm));
        assert_eq!(result.matches("self.finish_drop(").count(), 1);
        assert_eq!(result.matches("AppEvent::Rdrop(..)").count(), 1);
        assert!(patch(source.replace(&arm, "_ => {}")).is_err());
        assert!(patch(source.replace(&arm, &format!("{arm} {arm}"))).is_err());
    }
}
