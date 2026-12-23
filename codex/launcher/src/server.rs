use crate::Launcher;
use anyhow::{Context, Result, bail, ensure};
use chrono::{Local, TimeZone};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use std::{
    cmp::Reverse,
    collections::HashSet,
    io::{self, Write},
    path::Path,
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{ChildStdin, ChildStdout},
    time::timeout,
};

// Each live query starts a separate app-server. Preserve home order for quota ties.
const MAX_ACCOUNT_SERVERS: usize = 8;

pub(crate) async fn account_queries<F: Future>(
    requests: impl Iterator<Item = F>,
) -> Vec<F::Output> {
    stream::iter(requests)
        .buffered(MAX_ACCOUNT_SERVERS)
        .collect()
        .await
}

pub fn display_time(seconds: i64) -> String {
    Local
        .timestamp_opt(seconds, 0)
        .single()
        .map(|t| t.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

fn chat_row(chat: &Value, account: &str, home: &Path) -> (Reverse<i64>, String) {
    let updated = chat["updatedAt"].as_i64().unwrap_or_default();
    let title = ["name", "preview"]
        .into_iter()
        .filter_map(|k| chat[k].as_str())
        .find(|s| !s.is_empty())
        .unwrap_or("(untitled)");
    let cwd = chat["cwd"].as_str().unwrap_or_default();
    let cwd = cwd
        .strip_prefix(home.to_string_lossy().as_ref())
        .filter(|s| s.starts_with('/'))
        .map_or_else(|| cwd.to_owned(), |rest| format!("~{rest}"));
    let id = chat["id"].as_str().unwrap_or_default();
    let row = [id, account, &display_time(updated), title, &cwd].map(|s| {
        s.replace(
            |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'),
            " ",
        )
        .trim()
        .to_owned()
    });
    (Reverse(updated), row.join("\t"))
}

pub struct Server {
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    id: u64,
}

impl Server {
    async fn send(&mut self, message: Value) -> Result<()> {
        let mut line = serde_json::to_vec(&message)?;
        line.push(b'\n');
        self.input.write_all(&line).await?;
        Ok(())
    }

    pub async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        self.id += 1;
        self.send(json!({"id": self.id, "method": method, "params": params}))
            .await?;
        while let Some(line) = self.output.next_line().await? {
            if line.trim().is_empty() {
                continue;
            }
            let mut message: Value = serde_json::from_str(&line)?;
            if message["id"] != self.id {
                continue;
            }
            if !message["error"].is_null() {
                bail!("{method} failed ({})", message["error"]["code"]);
            }
            return Ok(message["result"].take());
        }
        bail!("Codex closed during {method}")
    }
}

impl Launcher {
    pub async fn rpc<T>(
        &self,
        home: &Path,
        experimental: bool,
        query: impl AsyncFnOnce(&mut Server) -> Result<T>,
    ) -> Result<T> {
        // Probe only the saved login. Never use an API key from the parent shell.
        let mut child = self
            .for_account(home)
            .args(["app-server", "--stdio"])
            .env_remove("OPENAI_API_KEY")
            .env_remove("CODEX_API_KEY")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut server = Server {
            input: child.stdin.take().unwrap(),
            output: BufReader::new(child.stdout.take().unwrap()).lines(),
            id: 0,
        };
        let result = timeout(Duration::from_secs(20), async {
            let mut init = json!({"clientInfo":{"name":"local-chat-picker","version":"1"}});
            if experimental {
                init["capabilities"] = json!({"experimentalApi":true});
            }
            server.request("initialize", init).await?;
            server.send(json!({"method":"initialized"})).await?;
            query(&mut server).await
        })
        .await;
        // Close stdin and reap the server before exec, even if it ignores EOF.
        drop(server);
        if timeout(Duration::from_millis(100), child.wait())
            .await
            .is_err()
        {
            let _ = child.kill().await;
        }
        result.context("Codex app server timed out")?
    }

    pub async fn chats(&self, args: &[&str], shared: bool) -> Result<()> {
        const USAGE: &str =
            "Usage: codex chats [--last | --list [--archived] [--include-non-interactive]]";
        if args.contains(&"-h") || args.contains(&"--help") {
            println!("{USAGE}");
            return Ok(());
        }
        ensure!(
            args.contains(&"--list")
                && args
                    .iter()
                    .all(|a| matches!(*a, "--list" | "--archived" | "--include-non-interactive")),
            USAGE
        );
        let mut params = json!({"limit":100, "sortKey":"updated_at", "modelProviders":[],
            "sourceKinds":["cli","vscode"], "archived":args.contains(&"--archived"), "useStateDbOnly":true});
        if args.contains(&"--include-non-interactive") {
            params["sourceKinds"] = json!(["cli", "vscode", "exec", "appServer"]);
        }
        let homes = if shared {
            vec![("shared".into(), self.root.clone())]
        } else {
            self.homes()?
        };
        let pages = account_queries(homes.iter().map(|(account, home)| {
            let mut params = params.clone();
            self.rpc(home, false, async move |server| {
                let mut rows = Vec::new();
                let mut cursors = HashSet::new();
                loop {
                    let page = server.request("thread/list", params.clone()).await?;
                    let data = page["data"].as_array().context("Missing thread list")?;
                    // Discard the full RPC page before loading the next one.
                    rows.extend(data.iter().map(|chat| chat_row(chat, account, &self.home)));
                    let Some(cursor) = page["nextCursor"].as_str().filter(|s| !s.is_empty()) else {
                        break;
                    };
                    ensure!(
                        cursors.insert(cursor.to_owned()),
                        "Repeated cursor from thread/list"
                    );
                    params["cursor"] = json!(cursor);
                }
                Ok(rows)
            })
        }))
        .await;
        let mut rows = Vec::new();
        let mut failed = false;
        for ((account, _), result) in homes.into_iter().zip(pages) {
            match result {
                Ok(page) if rows.is_empty() => rows = page,
                Ok(page) => rows.extend(page),
                Err(e) => {
                    eprintln!("[codex] {account}: {e}");
                    failed = true;
                }
            }
        }
        rows.sort_by_key(|r| r.0);
        let mut out = io::stdout().lock();
        for (_, row) in rows {
            if let Err(e) = writeln!(out, "{row}") {
                if e.kind() == io::ErrorKind::BrokenPipe {
                    break;
                }
                return Err(e.into());
            }
        }
        if failed {
            std::process::exit(1)
        }
        Ok(())
    }
}

#[tokio::test]
async fn account_queries_bound_concurrency_and_keep_input_order() {
    use std::cell::Cell;
    let active = Cell::new(0);
    let peak = Cell::new(0);
    let jobs = 0..(3 * MAX_ACCOUNT_SERVERS);
    let result = account_queries(jobs.clone().map(|index| {
        let (active, peak) = (&active, &peak);
        async move {
            active.set(active.get() + 1);
            peak.set(peak.get().max(active.get()));
            if index % 2 == 0 {
                tokio::task::yield_now().await;
            }
            active.set(active.get() - 1);
            index
        }
    }))
    .await;
    assert_eq!(result, jobs.collect::<Vec<_>>());
    assert!((2..=MAX_ACCOUNT_SERVERS).contains(&peak.get()));
}
