#!/usr/bin/env python3
"""Patch existing Markdown and terminal render paths, without adding commands."""
from pathlib import Path
import re
import shutil
import sys


def patch_build_profile(change):
    # Keep release optimizations across the full rendering and input path.
    # Avoid cross-crate LTO's link-time memory cost on shared hosts.
    change('../../Cargo.toml', '[profile.release]', """[profile.inline-release]
inherits = "release"
opt-level = 3
lto = false
codegen-units = 16
debug = "none"
strip = "symbols"

[profile.release]""")


def patch_ssh_sidebar(root, change):
    # Older Codex releases have no animated sidebar. For supported layouts
    # keep the upstream preference locally and skip intermediate widths on SSH.
    sidebar = 'app/sidebar.rs'
    if not (root / sidebar).is_file() or not (root / 'app/pane_motion.rs').is_file():
        return
    change(sidebar, 'let animate = allowed\n        && area.width >= side_pane::MIN_SPLIT_WIDTH',
           'let animate = allowed\n        && !crate::terminal_capabilities::is_ssh_session()'
           '\n        && area.width >= side_pane::MIN_SPLIT_WIDTH')


def apply(root):
    root=Path(root)/'codex-rs/tui/src'
    edits={}
    def change(name,old,new):
        text = edits[name] if name in edits else (root / name).read_text()
        if text.count(old)!=1: raise RuntimeError(f'Incompatible Codex source: {name}: {old[:70]!r}')
        edits[name]=text.replace(old,new,1)
    change('../../Cargo.toml','members = [','members = [\n    "inline-raster",')
    patch_build_profile(change)
    patch_ssh_sidebar(root, change)
    change('../Cargo.toml','[dependencies]','[dependencies]\ncodex-inline-raster = { path = "../inline-raster" }')
    change('lib.rs','mod custom_terminal;','mod inline_raster;\nmod inline_media;\nmod frame_output;\nmod custom_terminal;')
    change('tui.rs','pub type Terminal = CustomTerminal<CrosstermBackend<Stdout>>;',
           'pub type Terminal = CustomTerminal<CrosstermBackend<crate::frame_output::FrameWriter<Stdout>>>;')
    change('tui.rs','fn cursor_position_with_crossterm(backend: &mut CrosstermBackend<Stdout>) -> Position {',
           'fn cursor_position_with_crossterm(backend: &mut CrosstermBackend<crate::frame_output::FrameWriter<Stdout>>) -> Position {')
    # Both terminal constructors share the same stdout type. Outside a draw,
    # queries and startup/exit operations retain their normal immediate flush.
    text = edits['tui.rs']
    expected='CrosstermBackend::new(stdout())'
    if text.count(expected)!=2: raise RuntimeError('Incompatible terminal constructors')
    edits['tui.rs']=text.replace(expected,'CrosstermBackend::new(crate::frame_output::FrameWriter::new(stdout()))')
    for name in ('draw', 'draw_with_resize_reflow'):
        text=edits['tui.rs']
        # Visibility changed to pub(crate) for resize/reflow in Codex 0.172.
        # Match the named method through its closing brace, independently of
        # visibility and adjacent methods, while keeping body checks strict.
        methods=list(re.finditer(r'^    pub(?:\(crate\))? fn '+name+r'\(\n.*?^    }\n',
                                 text, re.MULTILINE | re.DOTALL))
        if len(methods)!=1: raise RuntimeError(f'Incompatible TUI draw method: {name}')
        method=methods[0]
        section=method[0]
        before='        stdout().sync_update(|_| {'
        after='''        let mut frame_writer = self.terminal.backend().writer().clone();
        let output_frame = frame_writer.begin_frame();
        frame_writer.sync_update(|_| {'''
        if section.count(before)!=1: raise RuntimeError('Incompatible TUI draw boundary')
        ending='        })??;\n        Ok(())'
        if section.count(ending)!=1: raise RuntimeError(f'Incompatible TUI draw completion: {name}')
        section=section.replace(before,after).replace(ending,
            '        })??;\n        output_frame.finish()?;\n        Ok(())')
        edits['tui.rs']=text[:method.start()]+section+text[method.end():]
    change('tui.rs', '        let frame_requester = FrameRequester::new(draw_tx.clone());', '''        let frame_requester = FrameRequester::new(draw_tx.clone());
        let inline_requester = frame_requester.clone();
        crate::inline_media::set_wake(move || inline_requester.schedule_frame());''')
    change('tui/event_stream.rs', '                self.terminal_focused.store(true, Ordering::Relaxed);', '                self.terminal_focused.store(true, Ordering::Relaxed);\n                crate::inline_media::set_focused(true);')
    change('tui/event_stream.rs', '                self.terminal_focused.store(false, Ordering::Relaxed);', '                self.terminal_focused.store(false, Ordering::Relaxed);\n                crate::inline_media::set_focused(false);')
    probe = 'terminal_capabilities/terminal_probe.rs'
    if not (root/probe).exists():
        probe = 'terminal_probe.rs'
    change(probe, '        tty.write_all(&query)?;', '''        let inline_query = crate::inline_media::probe_query();
        let query_inline = !inline_query.is_empty();
        query.extend_from_slice(&inline_query);
        tty.write_all(&query)?;''')
    # Keep upstream's additional startup probes (including 0.172's Herdr
    # graphics detection) and replay parser; filter only our own replies.
    change(probe, '            query_identity,\n', '            query_inline,\n            query_identity,\n')
    if '= parse_startup_input(&buffer,' in edits[probe]:
        change(probe, '= parse_startup_input(&buffer,', '= parse_startup_input(&crate::inline_media::filter_probe(&buffer),')
    else:
        change(probe, '        crossterm::event::buffer_input(&startup_replay_input(&buffer))?;', '        crossterm::event::buffer_input(&startup_replay_input(&crate::inline_media::filter_probe(&buffer)))?;')
    change(probe, '        query_identity: bool,\n', '        query_inline: bool,\n        query_identity: bool,\n')
    change(probe, '            if startup_probe_complete(&probe, keyboard_probe)', '            let inline_complete = !query_inline || crate::inline_media::observe_probe(buffer);\n            if startup_probe_complete(&probe, keyboard_probe) && inline_complete')
    change('markdown_render/math.rs','        let mut result = Self {',"        Self::new_with_cwd(input, options, width, None)\n    }\n\n    pub(super) fn new_with_cwd(input: &'a str, options: Options, width: Option<usize>, cwd: Option<&std::path::Path>) -> Self {\n        let mut result = Self {")
    change('markdown_render/math.rs',r'''        if !input.contains('$') && !input.contains("\\(") && !input.contains("\\[") {''',r'''        if !input.contains('$') && !input.contains("\\(") && !input.contains("\\[") && !input.contains("![") {''')
    if '                render::render(formula, display)' in edits['markdown_render/math.rs']:
        change('markdown_render/math.rs','                render::render(formula, display)','                (if display { crate::inline_media::render("display_math", &input[span.clone()], width, cwd) } else { None })\n                    .or_else(|| render::render(formula, display))')
    else:
        # Codex 0.166 returns a layout with MathMode and required_width. Keep
        # that fallback and its width checks; native media replaces only a
        # standalone display, respecting the upstream math preference/budget.
        change('markdown_render/math.rs',
               '            let rendered = rendered\n                .map(|math| math.text)',
               '''            let rendered = (if display
                && super::preferences::current().math
                && formula.len() < MAX_MATH_BYTES
                && !containers.peek().is_some_and(|range| range.contains(&start))
            {
                crate::inline_media::render("display_math", &input[span.clone()], width, cwd)
            } else {
                None
            })
                .or_else(|| rendered.map(|math| math.text))''')
    change('markdown_render/math.rs','        result\n    }\n\n    pub(super) fn events','''        for (event, range) in Parser::new_ext(input, options).into_offset_iter() {
            if let Event::Start(Tag::Image {dest_url, ..})=event
                && input[..range.start].rsplit('\\n').next().unwrap_or("").trim().is_empty()
                && input[range.end..].split('\\n').next().unwrap_or("").trim().is_empty()
                && let Some(rendered)=crate::inline_media::render("image", &dest_url, width, cwd) {
                result.markdown.to_mut().replace_range(range.clone(), &"$".repeat(range.len()));
                result.replacements.push((range,rendered));
            }
        }
        result.replacements.sort_by_key(|(range,_)|range.start);
        result
    }

    pub(super) fn events''')
    settings = '    let local_settings = local_settings.for_tui(&tui);'
    if settings not in edits['lib.rs']:
        settings = '    let local_settings = crate::local_settings::LocalSettings::for_tui(&config, &tui);'
    change('lib.rs', settings, '    crate::inline_media::set_active(mode.is_owned());\n' + settings)
    change('markdown_render.rs','let math = math::MathMarkdown::new(input, options, width);','let math = math::MathMarkdown::new_with_cwd(input, options, width, cwd);')
    if 'if let ([line], Some(link))' in (root/'history_cell/patches.rs').read_text():
        change('history_cell/patches.rs', '''        vec![truncate_line_with_ellipsis_if_overflow(
            line,
            width as usize,
        )]''', '''        let mut lines = vec![truncate_line_with_ellipsis_if_overflow(line, width as usize)];
        crate::inline_media::append_image_lines(&mut lines, &self.path_label, width);
        lines''')
        change('history_cell/patches.rs', 'if let ([line], Some(link)) = (lines.as_mut_slice(), &self.link)',
               'if let (Some(line), Some(link)) = (lines.first_mut(), &self.link)')
        change('history_cell/patches.rs', '''        adaptive_wrap_hyperlink_lines(
            &[line],''', '''        let mut lines = adaptive_wrap_hyperlink_lines(
            &[line],''')
        change('history_cell/patches.rs', '''                .subsequent_indent("  ".into()),
        )
    }

    fn raw_lines(&self)''', '''                .subsequent_indent("  ".into()),
        );
        let mut media = Vec::new();
        crate::inline_media::append_image_lines(&mut media, &self.path_label, width);
        lines.extend(plain_hyperlink_lines(media));
        lines
    }

    fn raw_lines(&self)''')
    else:
        patch_legacy_view_image(change)
    if (root/'sidebar_image.rs').exists():
        document=(root/'app/sidebar_document.rs').read_text()
        patch_pdf(change, document)
        sidebar=(Path(__file__).parent/'sidebar_pdf.rs').read_text()
        if 'pub(crate) enum HintFocus' in (root/'footer_hint.rs').read_text():
            sidebar=sidebar.replace('crate::footer_hint::shortcut(', 'crate::footer_hint::Hint::key(')
            sidebar=sidebar.replace('crate::footer_hint::HintLine::new(hints, area.width)',
                                    'crate::footer_hint::HintFocus::Active.render_row(hints, area.width)')
        (root/'sidebar_pdf.rs').write_text(sidebar)
        ropen=(Path(__file__).parent/'ropen.rs').read_text()
        if 'let resolver = server.file_system();' in document:
            ropen=ropen.replace('server.request_view()', 'server.file_system()')
        if 'enum DocumentSource' in document:
            ropen=ropen.replace('(doc.source, Some(doc.path.parent()?))',
                'let DocumentSource::File { thread, .. } = doc.source else { return None; };\n            (thread, Some(doc.path.parent()?))')
        (root/'app/ropen.rs').write_text(ropen)
    # Don't start a desktop session just to read motion preferences over SSH.
    motion = 'system_motion.rs'
    if (root/motion).is_file():
        marker = '        let connection = zbus::Connection::session().await.ok()?;'
        change(motion, marker, marker + '''
        if std::env::var_os("SSH_CONNECTION").is_some()
            && std::env::var_os("DISPLAY").is_none()
            && std::env::var_os("WAYLAND_DISPLAY").is_none()
        {
            let bus = zbus::fdo::DBusProxy::new(&connection).await.ok()?;
            let portal = zbus::names::BusName::try_from("org.freedesktop.portal.Desktop").ok()?;
            if !bus.name_has_owner(portal).await.ok()? {
                return None;
            }
        }''')
    # Keep the logical marker intact until both plaintext and Markdown have
    # resolved their byte offsets, including drags starting inside an image.
    change('transcript_view/text.rs', '        let offsets = &row.visual.as_ref()?.offsets;\n        let column = usize::from(column).saturating_sub(row.first_column);',
           '''        let column = usize::from(column).saturating_sub(row.first_column);
        if let Some(hit) = crate::inline_media::math_hit(&self.text[row.source.clone()], column) {
            return Some(row.source.start + hit.start..row.source.start + hit.end);
        }
        let offsets = &row.visual.as_ref()?.offsets;''')
    change('transcript_view/selection.rs', '        Some(text)\n    }\n\n    /// A PRIMARY write',
           '        Some(crate::inline_media::copy_math(text))\n    }\n\n    /// A PRIMARY write')
    change('markdown_copy.rs', '    (out, CopyFormat::Markdown)\n}',
           '    (crate::inline_media::copy_math(out), CopyFormat::Markdown)\n}')
    patch_account_startup(root, change)
    patch_shared_history(root, change, edits)
    patch_terminal(root, change)
    for name,text in edits.items(): (root/name).write_text(text)
    for name in ('frame_output.rs', 'inline_media.rs', 'inline_kitty.rs'):
        shutil.copyfile(Path(__file__).parent / name, root / name)
    (root/'inline_raster.rs').write_text('pub(crate) use codex_inline_raster::*;\n')
    raster=root/'../../inline-raster'
    (raster/'src').mkdir(parents=True,exist_ok=True)
    (raster/'Cargo.toml').write_text((Path(__file__).parent/'raster.Cargo.toml').read_text())
    (raster/'src/lib.rs').write_text((Path(__file__).parent/'inline_raster.rs').read_text())


def patch_account_startup(root, change):
    # Factor out upstream's terminal constructor so both paths paint exactly
    # once. Keep the same event stream, draft, paste state and submission intent.
    name = 'startup_orchestration.rs'
    src = (root/name).read_text()
    start = src.index('    let (initialized_terminal, terminal_restore_guard) =')
    size = src.index('    // Snapshot the backend size', start)
    unpack = src.index('    let startup_presentation::StartupPresentation', size)
    finish = src.index('    screen.use_alt_screen =', unpack)
    end = src.index('    let implicit_connection =', finish)
    constructor = src[start:size] + src[finish:end].replace(
        '    let mut startup_draft = startup_draft::StartupDraft::new(',
        '    startup_draft::StartupDraft::new(').rstrip().removesuffix('?;')
    change(name, src[start:end], src[unpack:finish].replace('mut screen,','screen,') + '''
    let mut startup_draft = match early_draft {
        Some(draft) => draft,
        None => open_draft(&cli, initial_screen, session_action, screen, &local_settings).await?,
    };
    let terminal_size_tags = crate::terminal_size_telemetry::tags(
        startup_draft.tui_mut().terminal.last_known_screen_size,
    );

''')
    action = src[src.index('    let session_action = if cli.fork_picker'):src.index('    // Local-daemon discovery')]
    change(name, action, '')
    marker = 'pub(super) async fn run_main_inner('
    change(name, marker, '''async fn open_draft(
    cli: &Cli,
    initial_screen: startup_draft::StartupDraftInitialScreen,
    session_action: startup_draft::StartupDraftSessionAction,
    mut screen: startup_draft::StartupScreen,
    local_settings: &crate::local_settings::LocalSettings,
) -> std::io::Result<startup_draft::StartupDraft> {
''' + constructor + '''
}

''' + marker)
    # Only local presentation settings are needed for editing. Resolve the
    # selected home before loading its policy, configuration or app server.
    marker = '    let (sandbox_mode, approval_policy) = if cli.dangerously_bypass_approvals_and_sandbox {'
    change(name, marker, action + '''
    let early_draft = if let Some(socket) = std::env::var_os("CODEX_INLINE_SELECT") {
        use tokio::io::AsyncReadExt;
        let stream = tokio::net::UnixStream::connect(socket).await?;
        let preview = startup_presentation::load(
            &cli,
            find_codex_home()?.as_path(),
            loader_overrides.clone(),
            cli.config_overrides.parse_overrides().map_err(std::io::Error::other)?,
            config_cwd_for_app_server_target(cli.cwd.as_deref(), &AppServerTarget::Embedded, false)?,
        ).await?;
        let initial = if cli.resume_picker || cli.fork_picker || cli.agents_overview {
            startup_draft::StartupDraftInitialScreen::SessionPicker
        } else {
            startup_draft::StartupDraftInitialScreen::Composer
        };
        let mut draft = open_draft(&cli, initial, session_action, preview.screen, &preview.local_settings).await?;
        let mut bytes = Vec::new();
        draft.run_until(stream.take(65536).read_to_end(&mut bytes)).await??;
        let response: Result<(String, Vec<String>), String> = serde_json::from_slice(&bytes)?;
        let (label, defaults) = response.map_err(std::io::Error::other)?;
        cli.config_overrides.raw_overrides.splice(0..0, defaults);
        draft.tui_mut().insert_history_lines(vec![format!("[codex] Account: {label}").into()]);
        Some(draft)
    } else {
        None
    };
''' + marker)


def patch_shared_history(root, change, edits):
    # Use the resolved SQLite root for rollout files and locks when opted in.
    change('../../core/src/rollout.rs', '''impl codex_rollout::RolloutConfigView for Config {
    fn codex_home(&self) -> &std::path::Path {
        self.codex_home.as_path()
    }''', '''impl Config {
    pub fn shared_history_home(&self) -> Option<&std::path::Path> {
        let history = self.sqlite_config().home();
        (std::env::var_os("CODEX_INLINE_HISTORY_HOME").as_deref() == Some(history.as_os_str()))
            .then_some(history)
    }

    pub fn history_home(&self) -> &std::path::Path {
        self.shared_history_home()
            .unwrap_or(self.codex_home.as_path())
    }
}

impl codex_rollout::RolloutConfigView for Config {
    fn codex_home(&self) -> &std::path::Path {
        self.history_home()
    }''')
    builder = '../../core/src/thread_store_builder.rs'
    change(builder, 'let codex_home = config.codex_home.to_path_buf();',
           'let codex_home = config.history_home().to_path_buf();')
    change(builder, '                        config.codex_home.to_path_buf(),',
           '                        config.history_home().to_path_buf(),')
    processor = '../../app-server/src/request_processors/thread_processor.rs'
    change(processor, '                            &self.config.codex_home,',
           '                            self.config.history_home(),')

    # A background server for another login may predate the shared-root setting.
    startup = 'startup_orchestration.rs'
    cloud = '\n        && !cli.cloud.enabled' if 'cli.cloud.enabled' in (root/startup).read_text() else ''
    marker = '    let mut launch_loader_overrides = loader_overrides.clone();'
    change(startup, marker, '''    if explicit_remote_endpoint.is_none()''' + cloud + '''
        && std::env::var_os("CODEX_INLINE_HISTORY_HOME")
            .is_some_and(|history| history.as_os_str() != codex_home.as_os_str())
    {
        cli.no_daemon = true;
    }
''' + '\n' + marker)

    # The saved-chat picker may span local logins. Leave the shared query
    # builder alone: parent deletion also uses it to enumerate children.
    side = 'app_server_session/side_chat_history.rs'
    if (root/side).is_file():
        focus = 'app/side_focus.rs'
        change(focus, '        let codex_home = self.config.codex_home.clone();',
               '''        let shared_history = self.config.shared_history_home().is_some();
        let codex_home = self.config.history_home().to_path_buf();''')
        change(focus, '.list_saved_side_chats(parent, codex_home.as_path())',
               '.list_saved_side_chats(parent, codex_home.as_path(), shared_history)')
        change(side, '''        codex_home: &Path,
    ) -> Result<Vec<SideChat>> {
        let Some(query) = self.attached_side_chat_query(parent).await? else {''',
               '''        codex_home: &Path,
        shared_history: bool,
    ) -> Result<Vec<SideChat>> {
        let Some(mut query) = self.attached_side_chat_query(parent).await? else {''')
        change(side, '        let threads = self.list_attached_threads(query).await?;',
               '''        query.current_account_only = !shared_history;
        let threads = self.list_attached_threads(query).await?;''')
        # Upstream test fixtures use isolated homes. Keep their account filter.
        for test in ('app/tests.rs', 'app/tests/side_chat_policy_tests.rs'):
            if (root/test).is_file():
                text = edits[test] if test in edits else (root/test).read_text()
                edits[test] = text.replace(
                    '.list_saved_side_chats(parent, app.config.codex_home.as_path())',
                    '.list_saved_side_chats(parent, app.config.codex_home.as_path(), false)')

    # Only local picker requests opt out of account-scoped discovery.
    picker = 'resume_picker.rs'
    change(picker, '    let has_multiple_backends = app_servers.len() > 1;',
           '''    let show_all = show_all
        || (!uses_remote_filesystem && config.shared_history_home().is_some());
    let has_multiple_backends = app_servers.len() > 1;''')
    change(picker, '                    let params = thread_list_params(',
           '                    let mut params = thread_list_params(')
    change(picker, '                    let page = tokio::select! {',
           '''                    if !uses_remote_filesystem
                        && !app_server.uses_remote_workspace()
                        && config.as_ref().is_some_and(|config| config.shared_history_home().is_some())
                    {
                        params.current_account_only = false;
                    }
                    let page = tokio::select! {''')

    lookup = 'discover_threads' if '.discover_threads(latest_session_lookup_params(' in (root/'lib.rs').read_text() else 'thread_list'
    change('lib.rs', f'''        let response = app_server
            .{lookup}(latest_session_lookup_params(
                model_providers.clone(),
                cwd_filter,
                include_non_interactive,
                lookup_mode,
            ))
            .await;''', f'''        let mut params = latest_session_lookup_params(
            model_providers.clone(),
            cwd_filter,
            include_non_interactive,
            lookup_mode,
        );
        if !uses_remote_workspace && config.shared_history_home().is_some() {{
            params.current_account_only = false;
        }}
        let response = app_server.{lookup}(params).await;''')
    change('lib.rs', '    } else if cli.resume_last {\n        let filter_cwd = latest_session_cwd_filter(',
           '''    } else if cli.resume_last {
        let show_all = cli.resume_show_all
            || (!uses_remote_workspace && config.shared_history_home().is_some());
        let filter_cwd = latest_session_cwd_filter(''')
    change('lib.rs', '            cli.resume_show_all,\n        );',
           '            show_all,\n        );')
    change('lib.rs', '''    Ok(named_session_lookup::lookup(
        app_server,
        config.codex_home.as_path(),''', '''    Ok(named_session_lookup::lookup(
        app_server,
        config.history_home(),''')
    history = 'app_server_session/rollout_history.rs'
    change(history, 'try_acquire_rollout_maintenance_lock(config.codex_home.as_path())',
           'try_acquire_rollout_maintenance_lock(config.history_home())')
    title = 'self.restore_saved_chat_title(config.codex_home.as_path(),'
    if title in (root/history).read_text():
        change(history, title, 'self.restore_saved_chat_title(config.history_home(),')

    exec_src = '../../exec/src/lib.rs'
    change(exec_src, '                        current_account_only: true,',
           '                        current_account_only: config.shared_history_home().is_none(),')
    change(exec_src, 'find_thread_meta_by_name_str(&config.codex_home,',
           'find_thread_meta_by_name_str(config.history_home(),')


def patch_pdf(change, document):
    change('bottom_pane/shortcut_hud.rs',
           '        let area = self.render_overlay(viewport, frame.buffer);',
           '''        let area = self.render_overlay(viewport, frame.buffer);
        crate::inline_media::clip_viewports(&mut frame.inline_viewports, area);''')
    change('app/owned_transcript.rs',
           '                let buttons = close.paint(area, frame.buffer);',
           '''                let buttons = close.paint(area, frame.buffer);
                crate::inline_media::clip_viewports(&mut frame.inline_viewports, area);''')
    change('app/owned_transcript.rs',
           '        dialog.render(area, frame.buffer);',
           '''        dialog.render(area, frame.buffer);
        crate::inline_media::clip_viewports(&mut frame.inline_viewports, dialog.area(area));''')
    change('app/sidebar_document.rs', 'mod open_error;', 'mod open_error;\ninclude!("ropen.rs");')
    change('app.rs', 'mod sidebar_document;', 'mod sidebar_document;\npub(crate) use sidebar_document::RopenPress;')
    change('tui/link_pointer.rs', '    pub(crate) shape: PointerShape,',
           '    pub(crate) shape: PointerShape,\n    pub(crate) ropen_press: Option<crate::app::RopenPress>,')
    change('app.rs', '        if !composer_paste && Box::pin(self.handle_sidebar_input',
           '''        if self.handle_ropen_mouse(tui, app_server, &event) {
            return Ok(AppRunControl::Continue);
        }
        if !composer_paste && Box::pin(self.handle_sidebar_input''')
    change('app_event.rs', '    OpenSidebarDocument {', '    RopenFailed(String),\n    OpenSidebarDocument {')
    change('app/event_dispatch.rs', '            AppEvent::OpenSidebarDocument { backend_id, source, link } => {',
           '''            AppEvent::RopenFailed(message) => self.chat_widget.add_error_message(message),
            AppEvent::OpenSidebarDocument { backend_id, source, link } => {''')
    change('lib.rs', 'mod sidebar_image;', 'mod sidebar_image;\nmod sidebar_pdf;')
    change('sidebar_image.rs', '    Text(String),',
           '    Text(String),\n    Pdf(Box<crate::sidebar_pdf::SidebarPdf>),')
    name='app/sidebar_document.rs'
    change(name, '    Image(Box<SidebarImage>),',
           '    Image(Box<SidebarImage>),\n    Pdf(Box<crate::sidebar_pdf::SidebarPdf>),')
    change(name, '            Ok(DocumentContent::Image(image)) => State::Image(image),',
           '            Ok(DocumentContent::Image(image)) => State::Image(image),\n            Ok(DocumentContent::Pdf(pdf)) => State::Pdf(pdf),')
    change(name, '            State::Loading(started) => {', '''            State::Pdf(pdf) => pdf.paint(body, buf, &mut frame.inline_viewports, frames),
            State::Loading(started) => {''')
    change(name, '''    pub(super) fn owns_interaction_key(&self, key: KeyEvent) -> bool {
        matches!''', '''    pub(super) fn owns_interaction_key(&self, key: KeyEvent) -> bool {
        if let State::Pdf(pdf) = &self.state && pdf.owns_arrow(key) { return true; }
        matches!''')
    if 'async fn decode_document(' in document:
        patch_live_documents(change, name, document)
        return
    change(name, '''    pub(super) fn allows_tab_shortcut(&self, key: KeyEvent) -> bool {
        match''', '''    pub(super) fn allows_tab_shortcut(&self, key: KeyEvent) -> bool {
        if let State::Pdf(pdf) = &self.state && pdf.owns_arrow(key) { return false; }
        match''')
    change(name, '''tokio::task::spawn_blocking(move || match SidebarImage::decode(&bytes) {
                        Ok(image) => Ok(DocumentContent::Image(Box::new(image))),''',
           '''tokio::task::spawn_blocking(move || match crate::sidebar_pdf::SidebarPdf::decode_image(&bytes) {
                        Ok(image) => Ok(DocumentContent::Pdf(Box::new(image))),''')
    change(name, '''            let result = async {
                if (FileLink {''', '''            let result = async {
                if crate::sidebar_pdf::supports_path(&path.inferred_native_path_string()) {
                    let bytes = reader
                        .read_preview_file(source, &original_path, &path)
                        .await?;
                    tokio::task::spawn_blocking(move || {
                        crate::sidebar_pdf::SidebarPdf::decode(&bytes)
                            .map(|pdf| DocumentContent::Pdf(Box::new(pdf)))
                    }).await?
                } else if (FileLink {''')
    change(name, '                let escape = crate::key_hint::plain(KeyCode::Esc).is_press(*key);', '''                if let State::Pdf(pdf) = &mut doc.state
                    && pdf.handle_key(*key)
                {
                    tui.frame_requester().schedule_frame();
                    return true;
                }
                let escape = crate::key_hint::plain(KeyCode::Esc).is_press(*key);''')
    change(name, '''                if let Some(Document {
                    state: State::Ready { view, cells, .. },
                    link,''', '''                if let Some(Document { state: State::Pdf(pdf), .. }) = pane.documents.get_mut(&id)
                    && pdf.handle_mouse(mouse.kind, mouse.modifiers)
                {
                    tui.frame_requester().schedule_frame();
                    return true;
                }
                if let Some(Document {
                    state: State::Ready { view, cells, .. },
                    link,''')


def patch_live_documents(change, name, document):
    # 0.177 shares one decoder between watched files and model snapshots.
    # Keep the original read/cancellation and path-action handling intact.
    for line in document.splitlines():
        if 'State::Image(_)' in line:
            change(name, line, line.replace('State::Image(_)', 'State::Image(_) | State::Pdf(_)'))
    tab_key='    pub(super) fn allows_tab_shortcut(&self, key: KeyEvent, keymap: &RuntimeKeymap) -> bool {'
    change(name, tab_key, tab_key + '''
        if let State::Pdf(pdf) = &self.state && pdf.owns_arrow(key) { return false; }''')
    change(name, '    if !(FileLink {', '''    if crate::sidebar_pdf::supports_path(&path.inferred_native_path_string()) {
        return tokio::task::spawn_blocking(move || {
            crate::sidebar_pdf::SidebarPdf::decode(&bytes)
                .map(|pdf| DocumentContent::Pdf(Box::new(pdf)))
        }).await?;
    }
    if !(FileLink {''')
    decode='    tokio::task::spawn_blocking(move || match SidebarImage::decode(&bytes) {'
    change(name, decode, '''    if crate::inline_media::pdf_geometry().is_some() {
        return tokio::task::spawn_blocking(move || match crate::sidebar_pdf::SidebarPdf::decode_image(&bytes) {
            Ok(image) => Ok(DocumentContent::Pdf(Box::new(image))),
            Err(error) => AppServerSession::preview_text(bytes)
                .map(DocumentContent::Text)
                .map_err(|_| error),
        }).await?;
    }
''' + decode)
    enter='                if crate::key_hint::plain(KeyCode::Enter).is_press(*key)'
    change(name, enter, '''                if let State::Pdf(pdf) = &mut doc.state && pdf.handle_key(*key) {
                    tui.frame_requester().schedule_frame();
                    return true;
                }
''' + enter)
    mouse='                } else if let State::Ready { view, cells, .. } = &mut doc.state {'
    change(name, mouse, '''                } else if let State::Pdf(pdf) = &mut doc.state {
                    if pdf.handle_mouse(mouse.kind, mouse.modifiers) {
                        tui.frame_requester().schedule_frame();
                    }
                    None
''' + mouse)


def patch_legacy_view_image(change):
    change('history_cell/patches.rs', '''        vec![truncate_line_with_ellipsis_if_overflow(
            line,
            width as usize,
        )]
    }

    fn transcript_lines(&self, width: u16) -> Vec<Line<'static>> {
        PrefixedWrappedHistoryCell::new(
            Line::from(vec!["Viewed image ".bold(), self.path_label.clone().dim()]),''', '''        let mut lines = vec![truncate_line_with_ellipsis_if_overflow(line, width as usize)];
        crate::inline_media::append_image_lines(&mut lines, &self.path_label, width);
        lines
    }

    fn transcript_lines(&self, width: u16) -> Vec<Line<'static>> {
        let mut lines = PrefixedWrappedHistoryCell::new(
            Line::from(vec!["Viewed image ".bold(), self.path_label.clone().dim()]),''')
    change('history_cell/patches.rs', '''            Line::from(vec!["Viewed image ".bold(), self.path_label.clone().dim()]),
            vec!["• ".dim()],
            "  ",
        )
        .display_lines(width)
    }''', '''            Line::from(vec!["Viewed image ".bold(), self.path_label.clone().dim()]),
            vec!["• ".dim()],
            "  ",
        )
        .display_lines(width);
        crate::inline_media::append_image_lines(&mut lines, &self.path_label, width);
        lines
    }''')


def patch_terminal(root, change):
    terminal = (root/'custom_terminal.rs').read_text()
    modern = 'let mut images = std::mem::take(&mut frame.image_placements);' in terminal
    if modern:
        change('custom_terminal.rs', '    pub(crate) image_placements: Vec<crate::transcript_image::ImagePlacement>,',
               '    pub(crate) image_placements: Vec<crate::transcript_image::ImagePlacement>,\n    pub(crate) inline_viewports: Vec<crate::inline_media::Placement>,')
        change('custom_terminal.rs', '            image_placements: Vec::new(),',
               '            image_placements: Vec::new(),\n            inline_viewports: Vec::new(),')
        change('custom_terminal.rs', '        let mut images = std::mem::take(&mut frame.image_placements);',
               '        let mut images = std::mem::take(&mut frame.image_placements);\n        let inline_viewports = std::mem::take(&mut frame.inline_viewports);')
    change('custom_terminal.rs','    current: usize,','    current: usize,\n    inline_media: Vec<crate::inline_media::Placement>,\n    inline_geometry: Option<crate::inline_media::Geometry>,')
    change('custom_terminal.rs','            current: 0,','            current: 0,\n            inline_media: Vec::new(),\n            inline_geometry: None,')
    change('custom_terminal.rs', '        // Attempt to restore the cursor state', '        crate::inline_media::cleanup(&mut self.backend);\n        // Attempt to restore the cursor state')
    base='virtual_image_base' if 'self.virtual_image_base' in terminal else 'tmux_kitty_image_base'
    focus_anchor=('        let first_id = if let Some(base) = self.'+base+' {' if modern
                  else '        let changed = *retained_images != images;')
    change('custom_terminal.rs', focus_anchor, '''        // Commit focus restoration only after the observer has fresh coordinates.
        if crate::inline_media::defer_focus_frame() {
            self.current_buffer_mut().reset();
            return Ok(());
        }
''' + focus_anchor)
    prepare_anchor=('        // A text clear, focus highlight, or full repaint can erase an otherwise stable image.' if modern
                    else '        // Not every terminal or multiplexer hides intermediate cursor moves')
    prepare_media = ('        let mut media = crate::inline_media::prepare(self.current_buffer_mut());\n'
                     '        media.extend(inline_viewports);\n' if modern
                     else '        let media = crate::inline_media::prepare(self.current_buffer_mut());\n')
    change('custom_terminal.rs',prepare_anchor,prepare_media+'''        let geometry = (!media.is_empty() || !self.inline_media.is_empty()).then(crate::inline_media::geometry);
        let cached_media = geometry.is_some_and(|g| g.cached());
        let repaint_media = geometry != self.inline_geometry || media != self.inline_media || crate::inline_media::rows_changed(self.previous_buffer(), self.current_buffer(), &media);
        // Decode/resize/encode before clearing any previously visible pixels.
        let prepared_media = crate::inline_media::prepare_paint(if repaint_media || cached_media { &media } else { &[] }, geometry, repaint_media);
        let painted_media = if repaint_media { prepared_media.placements() } else { media.clone() };
        if repaint_media {
            let previous = self.inline_media.clone();
            crate::inline_media::dirty_exposed(self.previous_buffer_mut(), &previous, &painted_media);
        }

''' + prepare_anchor)
    change('custom_terminal.rs','        self.swap_buffers();\n\n        Backend::flush(&mut self.backend)?;','        self.inline_geometry=geometry;\n        self.inline_media=painted_media;\n        self.swap_buffers();\n\n        Backend::flush(&mut self.backend)?;')
    diff_anchor=('        let updates = diff_buffers(self.previous_buffer(), self.current_buffer());\n        let mut redraw = Vec::new();' if modern
                 else '        let updates = diff_buffers(self.previous_buffer(), self.current_buffer());\n        // A text clear, focus highlight, or full repaint may erase an otherwise stable image.')
    change('custom_terminal.rs',diff_anchor,diff_anchor.replace(
        '        let updates = diff_buffers(self.previous_buffer(), self.current_buffer());',
        '        let updates = diff_buffers(self.previous_buffer(), self.current_buffer());\n        let updates = protect_inline_media(updates, &painted_media, self.current_buffer());'))
    paint_anchor=('        self.flush_updates(updates)?;\n        *retained_images = images;' if modern
                  else '        self.flush_updates(updates)?;\n        if repaint_images {')
    change('custom_terminal.rs',paint_anchor,'''        if repaint_media || cached_media {
            // Send replacements before any clear can make tmux discard old
            // graphics. One staged write keeps text and SIXEL in stream order.
            if let Some(DrawCommand::Put { x, y, .. }) = updates.iter().rfind(|u| u.is_put()) {
                self.last_known_cursor_pos = Position { x: *x, y: *y };
            }
            let mut output = Vec::new();
            if cached_media { crate::inline_media::paint_before(&mut output, &prepared_media)?; }
            if !cached_media { crate::inline_media::paint_prepared(&mut output, &prepared_media)?; }
            draw(&mut output, updates.into_iter())?;
            // Client placements follow text because tmux knows only about its
            // text cells. Cached image bytes are uploaded just once.
            if cached_media { crate::inline_media::paint_prepared(&mut output, &prepared_media)?; }
            self.backend.write_all(&output)?;
        } else {
            self.flush_updates(updates)?;
        }
''' + paint_anchor.split('\n',1)[1])
    protected_diff='''// A trailing-row clear for selection outside an unchanged picture must not
// erase that picture. Split only those clears; ordinary frames keep the fast diff.
fn protect_inline_media(updates: Vec<DrawCommand>, media: &[crate::inline_media::Placement], buffer: &Buffer) -> Vec<DrawCommand> {
    if media.is_empty() { return updates; }
    let covered = |x, y| media.iter().any(|p| p.area().contains((x, y).into()));
    let mut protected = Vec::with_capacity(updates.len());
    for update in updates {
        match update {
            DrawCommand::Put { x, y, .. } if covered(x, y) => {},
            DrawCommand::ClearToEnd { x, y, bg } => {
                // tmux 3.6a invalidates every image on an EL row, even
                // when EL starts to the right of its rectangle. Use ordinary
                // cells across the entire tail of every image-bearing row.
                let image_row = media.iter().any(|p| y >= p.area().top() && y < p.area().bottom());
                if image_row {
                    for col in x..buffer.area.right() {
                        if !covered(col, y) {
                            protected.push(DrawCommand::Put { x: col, y, cell: buffer[(col, y)].clone() });
                        }
                    }
                } else {
                    protected.push(DrawCommand::ClearToEnd { x, y, bg });
                }
            },
            other => protected.push(other),
        }
    }
    protected
}

fn diff_buffers(a: &Buffer, b: &Buffer) -> Vec<DrawCommand> {'''
    if 'ClearToEnd { x: u16, y: u16 }' in terminal:
        protected_diff=protected_diff.replace('ClearToEnd { x, y, bg }','ClearToEnd { x, y }')
    change('custom_terminal.rs','fn diff_buffers(a: &Buffer, b: &Buffer) -> Vec<DrawCommand> {',protected_diff)

if __name__=='__main__': apply(sys.argv[1])
