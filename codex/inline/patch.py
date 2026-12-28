#!/usr/bin/env python3
"""Patch existing Markdown and terminal render paths, without adding commands."""
from pathlib import Path
import re
import sys
import subprocess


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


def patch_side_reasoning(patch):
    """Let /model edit only the current side chat's model and effort, even before its first turn."""
    selection = 'chatwidget/session_model_selection.rs'
    if not (patch.root / selection).is_file() or 'enum PickerScope' not in patch.source(selection):
        return  # 0.172 and 0.177 lack the per-session picker scope.

    change = patch.change
    change('slash_command.rs', 'SlashCommand::Copy\n                | SlashCommand::Archive',
           'SlashCommand::Model\n                | SlashCommand::Copy\n                | SlashCommand::Archive')
    change('bottom_pane/slash_commands.rs', 'SlashCommand::Ide,\n                SlashCommand::Rename,',
           'SlashCommand::Model,\n                SlashCommand::Ide,\n                SlashCommand::Rename,')

    popup = 'chatwidget/model_popups.rs'
    change('chatwidget.rs', 'mod model_popups;', 'mod model_popups;\nmod model_steps;')
    patch.edits['chatwidget/model_steps.rs'] = Path(__file__).with_name('model_steps.rs').read_text()
    change(popup, '    fn auto_model_order(', '    pub(super) fn auto_model_order(')
    marker = '    pub(crate) fn open_model_popup_with_presets(&mut self, presets: Vec<ModelPreset>) {'
    change(popup, marker, marker + '\n        let presets = self.picker_models(presets);')
    change(popup, '''        let presets: Vec<ModelPreset> = presets
            .into_iter()
            .filter(|preset| preset.show_in_picker)
            .collect();''', '''        if self.side_conversation_active() {
            self.open_all_models_popup_with_view_id(presets, MODEL_SELECTION_VIEW_ID);
            return;
        }''')
    change(popup, '''        let (mut auto_presets, other_presets): (Vec<ModelPreset>, Vec<ModelPreset>) = presets
            .into_iter()
            .partition(|preset| Self::is_auto_model(&preset.model));''',
           '''        let mut auto_presets = presets;
        let split = auto_presets.partition_point(|p| Self::is_auto_model(&p.model));
        let other_presets = auto_presets.split_off(split);''')
    change(popup, '        auto_presets.sort_by_key(|preset| Self::auto_model_order(&preset.model));\n', '')
    change(popup, '        if self.provider_requires_session_selection() {',
           '''        if self.side_conversation_active() {
            header.push("Changes apply only to this side chat.".dim().into());
        } else if self.provider_requires_session_selection() {''')
    change(selection, 'if self.provider_requires_session_selection() {',
           'if self.side_conversation_active() || self.provider_requires_session_selection() {')
    patch_model_shortcuts(change)
    change('chatwidget/model_command.rs', '    Ok(ModelCommand {', '''    let side_preset;
    let model = if chat.side_conversation_active() {
        if args.speed.is_some() {
            return Err("Side chats support model and reasoning changes only.".into());
        }
        side_preset = ChatWidget::side_model_preset(model.clone())
            .ok_or_else(|| format!("Model '{model_name}' is unavailable in side chats."))?;
        &side_preset
    } else {
        model
    };
    Ok(ModelCommand {''')


def patch_model_shortcuts(change):
    """Extend Alt+, and Alt+. across the models shown by /model."""
    shortcuts = 'chatwidget/reasoning_shortcuts.rs'
    change(shortcuts, 'fn reasoning_choices(', 'pub(super) fn reasoning_choices(')
    change(shortcuts, '        let Some(preset) = self.current_model_preset() else {',
           '''        let Some(preset) = self
            .model_catalog
            .models()
            .iter()
            .find(|p| p.model == current_model)
        else {''')
    change(shortcuts, '            preset.default_reasoning_effort\n',
           '            preset.default_reasoning_effort.clone()\n')
    change(shortcuts, '                .unwrap_or(preset.default_reasoning_effort)',
           '                .unwrap_or_else(|| preset.default_reasoning_effort.clone())')
    change(shortcuts, '''
    fn current_model_preset(&self) -> Option<ModelPreset> {
        let current_model = self.current_model();
        self.model_catalog
            .try_list_models()
            .ok()?
            .into_iter()
            .find(|preset| preset.model == current_model)
    }
''', '')
    change(shortcuts, 'use crossterm::event::KeyEvent;',
           'use crossterm::event::KeyCode;\nuse crossterm::event::KeyEvent;')
    change(shortcuts, '        let choices = reasoning_choices(&preset);',
           '''        let step_models = [',', '.']
            .into_iter()
            .any(|key| crate::key_hint::alt(KeyCode::Char(key)).is_press(key_event));
        let mut choices = reasoning_choices(preset);
        if self.side_conversation_active()
            || (step_models
                && self.effective_reasoning_effort() != Some(ReasoningEffortConfig::Persistent))
        {
            choices.retain(|effort| *effort != ReasoningEffortConfig::Persistent);
        }''')
    change(shortcuts, '''        let Some(next_effort) =
            next_reasoning_effort(&choices, Some(current_effort.clone()), direction)
        else {''', '''        let next = next_reasoning_effort(&choices, Some(current_effort.clone()), direction);
        // Ultra remains an explicit picker choice. At a boundary use the same
        // thread-scoped update as /model, without changing launch defaults.
        if step_models
            && matches!(next, None | Some(ReasoningEffortConfig::Ultra))
            && let Some((model, effort)) = self.adjacent_model_step(direction)
        {
            let select = self.select_session_model_action(model, Some(effort));
            select(&self.app_event_tx);
            return true;
        }
        let Some(next_effort) = next else {''')
    plan = 'if self.collaboration_modes_enabled() && self.active_mode_kind() == ModeKind::Plan {'
    change(shortcuts, plan, '''if self.side_conversation_active() {
            let select = self.select_session_model_action(current_model, Some(next_effort));
            select(&self.app_event_tx);
        } else ''' + plan)


class SourcePatch:
    """Read each upstream file once. Validate every edit before writing any output."""

    def __init__(self, root):
        self.root = root
        self.sources = {}
        self.edits = {}

    def source(self, name):
        if name not in self.sources:
            self.sources[name] = (self.root / name).read_text()
        return self.sources[name]

    def current(self, name):
        return self.edits[name] if name in self.edits else self.source(name)

    def change(self, name, old, new):
        text = self.current(name)
        start = text.find(old)
        if not old or start < 0 or text.find(old, start + len(old)) >= 0:
            reason = 'missing' if start < 0 else 'ambiguous'
            raise RuntimeError(f'Incompatible Codex source: {name}: {reason} {old[:90]!r}')
        self.edits[name] = text[:start] + new + text[start + len(old):]

    def write(self):
        for name, text in self.edits.items():
            path = self.root / name
            if not path.parent.is_dir():
                path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)


def apply(root, dispatch=None):
    root = Path(root) / 'codex-rs/tui/src'
    patch = SourcePatch(root)
    edits, change = patch.edits, patch.change
    change('../../Cargo.toml','members = [','members = [\n    "inline-raster",')
    patch_build_profile(change)
    patch_ssh_sidebar(root, change)
    patch_side_reasoning(patch)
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
    if 'if let ([line], Some(link))' in patch.source('history_cell/patches.rs'):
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
        document=patch.source('app/sidebar_document.rs')
        patch_dispatch(patch, dispatch)
        patch_drop_cache(patch)
        patch_ssh_clipboard(patch)
        patch_pdf(change, document)
        patch_account_switch(patch)
        sidebar=(Path(__file__).parent/'sidebar_pdf.rs').read_text()
        if 'pub(crate) enum HintFocus' in patch.source('footer_hint.rs'):
            sidebar=sidebar.replace('crate::footer_hint::shortcut(', 'crate::footer_hint::Hint::key(')
            sidebar=sidebar.replace('crate::footer_hint::HintLine::new(hints, area.width)',
                                    'crate::footer_hint::HintFocus::Active.render_row(hints, area.width)')
        edits['sidebar_pdf.rs'] = sidebar
        ropen=(Path(__file__).parent/'ropen.rs').read_text()
        if 'let resolver = server.file_system();' in document:
            ropen=ropen.replace('server.request_view()', 'server.file_system()')
        if 'enum DocumentSource' in document:
            ropen=ropen.replace('(doc.source, Some(doc.path.parent()?))',
                'let DocumentSource::File { thread, .. } = doc.source else { return None; };\n            (thread, Some(doc.path.parent()?))')
        edits['app/ropen.rs'] = ropen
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
    patch_account_startup(patch)
    patch_shared_history(patch)
    # The test TUI must wrap stdout and enable the same image variants as the real TUI.
    if (root/'transcript_image/composer.rs').is_file():
        patch_composer(patch)
        patch_draft_math(change)
        patch_graphics_reattach(change, probe)
        for name in ('app/sidebar_document_tests.rs', 'app/tests.rs', 'app/tests/key_chords.rs',
                     'app/tests/pagination_completion_tests.rs', 'tui/test_support.rs'):
            if (root/name).is_file():
                text = patch.current(name)
                text = re.sub(r'CrosstermBackend::new\(((?:std::io::)?stdout\(\))\)',
                              r'CrosstermBackend::new(crate::frame_output::FrameWriter::new(\1))', text)
                edits[name] = text.replace('Ok(DocumentContent::Image(_)) => panic!',
                                           'Ok(DocumentContent::Image(_) | DocumentContent::Pdf(_)) => panic!')
        edits[probe] = edits[probe].replace('                /*query_identity*/',
            '                /*query_inline*/ false,\n                /*query_identity*/')
    patch_terminal(patch)
    for name in ('frame_output.rs', 'inline_media.rs', 'inline_kitty.rs'):
        edits[name] = (Path(__file__).parent / name).read_text()
    edits['inline_raster.rs'] = 'pub(crate) use codex_inline_raster::*;\n'
    edits['../../inline-raster/Cargo.toml'] = (Path(__file__).parent / 'raster.Cargo.toml').read_text()
    edits['../../inline-raster/src/lib.rs'] = (Path(__file__).parent / 'inline_raster.rs').read_text()
    patch.write()


def patch_account_startup(patch):
    change = patch.change
    # Factor out upstream's terminal constructor so both paths paint exactly
    # once. Keep the same event stream, draft, paste state and submission intent.
    name = 'startup_orchestration.rs'
    src = patch.source(name)
    # Bound the extraction to the constructor, independently of any code
    # inserted or moved before and after it by newer upstream versions.
    def locate(marker, start=0):
        index = src.find(marker, start)
        if index == -1:
            raise RuntimeError(f'Incompatible Codex source: {name}: missing {marker!r}')
        return index

    start = locate('    let (initialized_terminal, terminal_restore_guard) =')
    size = locate('    // Snapshot the backend size', start)
    unpack = locate('    let startup_presentation::StartupPresentation', size)
    finish = locate('    screen.use_alt_screen =', unpack)
    draft = locate('    let mut startup_draft = startup_draft::StartupDraft::new(', finish)
    closing = '\n    )?;\n\n'
    end = locate(closing, draft) + len(closing)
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
    session = locate('    let session_action = if cli.fork_picker')
    action = src[session:locate('    // Local-daemon discovery', session)]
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
    # Only the account picker draws a preview. Wait for the accessibility
    # preference exactly once, keeping normal startup concurrent with discovery.
    preview_motion = ''
    if '        motion_ready,\n' in src:
        action += '    let mut motion_ready = std::pin::pin!(motion_ready);\n'
        preview_motion = '            motion_ready.as_mut(),\n'
        change(name, '        motion_ready,\n', """        if early_draft.is_some() {
            futures::future::Either::Left(std::future::ready(Ok(crate::system_motion::mode())))
        } else {
            futures::future::Either::Right(motion_ready)
        },
""")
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
''' + preview_motion + '''        ).await?;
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


def patch_shared_history(patch):
    root, change, edits = patch.root, patch.change, patch.edits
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
    cloud = '\n        && !cli.cloud.enabled' if 'cli.cloud.enabled' in patch.source(startup) else ''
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
                text = patch.current(test)
                edits[test] = text.replace(
                    '.list_saved_side_chats(parent, app.config.codex_home.as_path())',
                    '.list_saved_side_chats(parent, app.config.codex_home.as_path(), false)')

    # Only local picker requests opt out of account-scoped discovery.
    picker = 'resume_picker.rs'
    if 'backend.session.backend_id() == filter_owner' in patch.source(picker):
        # 0.179 resolves the directory filter per backend. Only the selected
        # local backend carries a config with an opted-in shared history.
        marker = '    let uses_remote_workspace = app_server.session.uses_remote_workspace();'
        change(picker, marker, marker + '''
    let show_all = show_all
        || (!app_server.uses_remote_filesystem
            && app_server.config.as_ref().is_some_and(|c| c.shared_history_home().is_some()));''')
    else:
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

    lookup = 'discover_threads' if '.discover_threads(latest_session_lookup_params(' in patch.source('lib.rs') else 'thread_list'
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
    if title in patch.source(history):
        change(history, title, 'self.restore_saved_chat_title(config.history_home(),')

    exec_src = '../../exec/src/lib.rs'
    change(exec_src, '                        current_account_only: true,',
           '                        current_account_only: config.shared_history_home().is_none(),')
    change(exec_src, 'find_thread_meta_by_name_str(&config.codex_home,',
           'find_thread_meta_by_name_str(config.history_home(),')


def patch_graphics_reattach(change, probe):
    # Query once per newly attached WezTerm. Never let a background observer
    # read stdin or send a graphics response to another pane's editor.
    change('app.rs', '''    fn prepare_frame_images(&mut self, tui: &tui::Tui) -> Option<crate::pets::ImageProtocol> {''',
           '''    fn prepare_frame_images(&mut self, tui: &tui::Tui) -> Option<crate::pets::ImageProtocol> {
        #[cfg(unix)]
        if crate::inline_media::take_recheck() {
            tui.event_broker.recheck_graphics();
        }''')
    change('tui/event_stream.rs', '    pub(crate) const SUSPEND_TIMEOUT_MESSAGE: &\'static str =',
           '''    pub(crate) fn recheck_graphics(&self) {
        // Keep any pending key/drag lookahead. Only suspend the tty reader.
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(state.source, EventBrokerState::Paused) {
            return;
        }
        state.source = EventBrokerState::Start;
        if let Some(palette) = state.palette.as_mut() {
            palette.pause();
        }
        // Dropping a stream only signals cancellation. Acquire the shared
        // reader before sending anything so a departing worker cannot read
        // the reply as keystrokes. Retry on the next tick during a paste.
        let reader = crossterm::event::TerminalEventStream::default();
        if reader.can_query() {
            let query = crate::inline_media::probe_query();
            if !query.is_empty()
                && let Err(err) = crate::terminal_probe::recheck_graphics(&query)
            {
                tracing::debug!(%err, "terminal graphics recheck failed");
            }
        }
        drop(reader);
        drop(state);
        let _ = self.resume_events_tx.send(());
    }

    pub(crate) const SUSPEND_TIMEOUT_MESSAGE: &'static str =''')
    change(probe, '    fn read_startup_probe(',
           '''    // As at startup, time-bound the reply and return unrelated input
    // (including pasted text) to the normal decoder, even on timeout.
    pub(crate) fn recheck_graphics(query: &[u8]) -> io::Result<()> {
        let mut tty = Tty::open()?;
        tty.write_all(query)?;
        let deadline = Instant::now() + super::DEFAULT_TIMEOUT;
        let mut buffer = Vec::new();
        let result = (|| -> io::Result<()> {
            while buffer.len() < MAX_STARTUP_PROBE_BYTES && Instant::now() < deadline {
                if !tty.poll_readable(deadline.saturating_duration_since(Instant::now()))? {
                    break;
                }
                tty.read_available(&mut buffer, deadline, MAX_STARTUP_PROBE_BYTES)?;
                if crate::inline_media::observe_probe(&buffer) {
                    break;
                }
            }
            Ok(())
        })();
        drop(tty);
        crossterm::event::buffer_input(&crate::inline_media::filter_probe(&buffer))?;
        result
    }

    fn read_startup_probe(''')


def patch_draft_math(change):
    # Use the transcript parser's escaping, currency and Markdown protection.
    # In the editor, copied displays can also sit in the middle of prose.
    math = 'markdown_render/math.rs'
    change('markdown_render.rs', 'mod math;', 'mod math;\npub(crate) use math::FormulaIndex;')
    change(math, '        let mut result = Self {', '''        Self::parse(input, options, width, cwd, None)
    }

    fn parse(input: &'a str, options: Options, width: Option<usize>,
             cwd: Option<&std::path::Path>, mut spans: Option<&mut Vec<Range<usize>>>) -> Self {
        let draft = spans.is_some();
        let mut result = Self {''')
    change(math, 'let rejected_display = display && line_has_text;',
           'let rejected_display = !draft && display && line_has_text;')
    change(math, '                    if !rejected_display\n', '                    if !draft && !rejected_display\n')
    change(math, '            let rendered = if super::preferences::current().math && formula.len() < MAX_MATH_BYTES {',
           '''            if let Some(ranges) = &mut spans {
                offset = span.end;
                if formula.len() < MAX_MATH_BYTES && !formula.trim().is_empty() {
                    ranges.push(start + open.len()..end);
                }
                continue;
            }
            let rendered = if super::preferences::current().math && formula.len() < MAX_MATH_BYTES {''')
    change(math, '                    let span = start..input.len();',
           '                    if draft { break; }\n                    let span = start..input.len();')
    change(math, '        for (event, range) in Parser::new_ext(input, options).into_offset_iter() {',
           '''        if draft { return result; }
        for (event, range) in Parser::new_ext(input, options).into_offset_iter() {''')
    change(math, 'mod render;', r'''mod render;

/// Store only byte ranges. Moving the caret never reparses or copies the draft.
#[derive(Debug, Default)]
pub(crate) struct FormulaIndex {
    revision: Option<u64>,
    spans: Vec<Range<usize>>,
}

impl FormulaIndex {
    pub(crate) fn nearest<'a>(&mut self, text: &'a str, revision: u64, cursor: usize) -> Option<&'a str> {
        if !super::preferences::current().math {
            return None;
        }
        if self.revision != Some(revision) {
            self.revision = Some(revision);
            self.spans.clear();
            if text.len() <= 65536 && text.contains(['$', '\\']) {
                let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
                MathMarkdown::parse(text, options, None, None, Some(&mut self.spans));
            }
        }
        let i = self.spans.partition_point(|span| span.end < cursor);
        let before = self.spans[..i].last();
        let after = self.spans.get(i);
        let span = match (before, after) {
            (Some(a), Some(b)) if cursor - a.end <= b.start.saturating_sub(cursor) => a,
            (_, Some(b)) => b,
            (a, None) => a?,
        };
        text.get(span.clone())
    }
}
''')
    change('bottom_pane/textarea.rs', '    wrap_cache: RefCell<Option<WrapCache>>,',
           '    formulas: RefCell<crate::markdown_render::FormulaIndex>,\n    wrap_cache: RefCell<Option<WrapCache>>,')
    change('bottom_pane/textarea.rs', '            wrap_cache: RefCell::new(None),',
           '            formulas: RefCell::default(),\n            wrap_cache: RefCell::new(None),')
    change('bottom_pane/textarea.rs', '    pub fn text(&self) -> &str {',
           '''    pub(super) fn draft_formula(&self) -> Option<&str> {
        self.formulas.borrow_mut().nearest(&self.text, self.text_revision, self.cursor_pos)
    }

    pub fn text(&self) -> &str {''')
    change('bottom_pane/chat_composer.rs', '    pub(crate) fn current_cursor(&self) -> usize {',
           '''    pub(super) fn draft_formula(&self) -> Option<&str> {
        if self.draft.is_bash_mode || !self.draft.input_enabled {
            return None;
        }
        self.draft.textarea.draft_formula()
    }

    pub(crate) fn current_cursor(&self) -> usize {''')
    change('bottom_pane/mod.rs', '    pub(crate) fn composer_local_images(&self) -> &[LocalImageAttachment] {',
           '''    pub(crate) fn draft_formula(&self) -> Option<&str> {
        self.composer.draft_formula()
    }

    pub(crate) fn composer_local_images(&self) -> &[LocalImageAttachment] {''')
    change('chatwidget/rendering.rs', '''        self.composer_images = if local && !self.bottom_pane.composer_local_images().is_empty()
            && self.no_modal_or_popup_active()''',
           '''        let active = local && self.no_modal_or_popup_active();
        let formula = active.then(|| self.bottom_pane.draft_formula()).flatten();
        self.composer_images = if active && (formula.is_some() || !self.bottom_pane.composer_local_images().is_empty())''')
    change('chatwidget/rendering.rs', '                protocol, cell_size, self.composer_images.take(), frames,\n            )',
           '''                protocol, cell_size, self.composer_images.take(), frames,
            ).map(|mut previews| {
                previews.update_formula(formula);
                previews
            })''')
    tile = 'transcript_image/composer.rs'
    change(tile, '    style: TileStyle,\n    frames: FrameRequester,', '''    style: TileStyle,
    math: crate::inline_media::FormulaPreview,
    frames: FrameRequester,''')
    change(tile, '            frames: frames.clone(),', '''            frames: frames.clone(),
            math: Default::default(),''')
    change(tile, '    /// In narrow panes keep the editable references instead of an empty strip.',
           '''    pub(crate) fn update_formula(&mut self, formula: Option<&str>) {
        self.math.update(formula.filter(|_| self.style.inline));
    }

    /// In narrow panes keep the editable references instead of an empty strip.''')
    change(tile, '''        if visible > 0 {
            HEIGHT
        } else {
            0
        }''', '''        let strip = if visible > 0 { HEIGHT } else { 0 };
        strip + self.math.tile(width).map_or(0, |tile| tile.area().height)''')
    change(tile, '        let mut x = area.x;', '''        self.math.request(area.width, self.style.cell_size, self.style.protocol, &self.frames);
        let mut x = area.x;''')
    change(tile, '        let mut ordered: Vec<_> = attachments.iter().collect();',
           '''        let strip = if visible > 0 { HEIGHT } else { 0 };
        if let Some(tile) = self.math.tile(area.width)
            && area.height >= strip + tile.area().height
        {
            let rect = Rect { x: area.x, y: area.y + strip, ..tile.area() };
            inline.push(tile.clone().at(rect));
        }
        if visible == 0 || area.height < HEIGHT { return; }
        let mut ordered: Vec<_> = attachments.iter().collect();''')


def patch_composer(patch):
    root, change = patch.root, patch.change
    # Only the local composer may read local paths. Leave transcript protocol detection alone.
    change('app.rs', '''        let protocol = protocol.filter(|_| {
            !self.app_server_target.uses_remote_workspace()
                && crate::projectless::has_only_local_environments(&self.environment_manager)
        });
        self.chat_widget
            .prepare_composer_images(protocol, cell_size, &tui.frame_requester());''',
           '''        let local = !self.app_server_target.uses_remote_workspace()
            && crate::projectless::has_only_local_environments(&self.environment_manager);
        let protocol = protocol.filter(|_| local);
        self.chat_widget
            .prepare_composer_images(local, protocol, cell_size, &tui.frame_requester());''')
    change('chatwidget/rendering.rs', '''    pub(crate) fn prepare_composer_images(
        &mut self,''', '''    pub(crate) fn prepare_composer_images(
        &mut self,
        local: bool,''')
    change('chatwidget/rendering.rs', '''        self.composer_images = protocol
            .filter(|_| {
                !self.bottom_pane.composer_local_images().is_empty()
                    && self.no_modal_or_popup_active()
            })
            .and_then(|protocol| {
                crate::transcript_image::composer::ComposerImages::for_terminal(
                    protocol,
                    cell_size,
                    self.composer_images.take(),
                    frames,
                )
            });''', '''        self.composer_images = if local && !self.bottom_pane.composer_local_images().is_empty()
            && self.no_modal_or_popup_active()
        {
            crate::transcript_image::composer::ComposerImages::for_terminal(
                protocol, cell_size, self.composer_images.take(), frames,
            )
        } else {
            None
        };''')
    change('bottom_pane/chat_composer/status_surface_tests.rs',
           '        crate::pets::ImageProtocol::Kitty,','        Some(crate::pets::ImageProtocol::Kitty),')
    for name, line in [('app/owned_transcript.rs','frame.image_placements.extend(previews.placements.take());'),
                       ('app.rs','frame.image_placements = previews.placements.take();')]:
        change(name, line, line + '\n                frame.inline_viewports.extend(previews.inline.take());')
    # The editor now has a separate reference row without a preview. With a
    # visible strip that row collapses and the six image rows take its place.
    status = 'bottom_pane/chat_composer/status_surface_tests.rs'
    change(status, '''        (true, 4, (0, 0, 1)),
        (true, 5, (0, 1, 1)),
        (true, 6, (0, 1, 1)),
        (true, 8, (0, 1, 1)),
        (true, 9, (4, 1, 1)),
        (true, 10, (4, 2, 1)),
        (false, 8, (0, 1, 1)),
        (false, 9, (4, 1, 1)),''', '''        (true, 4, (0, 0, 0)),
        (true, 5, (0, 0, 1)),
        (true, 6, (0, 1, 1)),
        (true, 10, (0, 2, 1)),
        (true, 11, (6, 1, 1)),
        (true, 12, (6, 2, 1)),
        (false, 10, (0, 1, 1)),
        (false, 11, (6, 1, 1)),''')
    change(status, 'height, 3 + expected.0', 'height, 3 + u16::from(expected.0 == 0) + expected.0')
    change(status, 'cap == 8 || cap == 9', 'cap == 10 || cap == 11')
    change(status, 'let hints_only = composer.layout_with_options(Rect::new(0, 0, 32, 8)',
           'let hints_only = composer.layout_with_options(Rect::new(0, 0, 32, 10)')
    change(status, '        (4, 0, 1)\n', '        (6, 0, 1)\n')

    snap = ('bottom_pane/chat_composer/snapshots/codex_tui__bottom_pane__chat_composer__'
            'status_surface__tests__thumbnails_fit_after_basic_footer_rows_and_before_extra_status.snap')
    if (root/snap).is_file():
        current = patch.source(snap)
        change(snap, current[current.index('height 8\n'):], '''height 10
|                                |
|› [Image #1]                    |
|  draft                         |
|                                |
|  one                           |
|  two…                          |
|      Plan mode (⇧tab to cycle) |

height 11
|                                |
|  [Image #1]                    |
|                                |
|                                |
|                                |
|                                |
|                                |
|› draft                         |
|                                |
|  one…                          |
|      Plan mode (⇧tab to cycle) |
''')
    # Click the actual label. Its following insertion point can now be below it.
    change('bottom_pane/chat_composer/mouse_tests.rs', '''        composer.render(area, &mut Buffer::empty(area));
        let (x, y) = composer.cursor_pos(area).unwrap();
        // Double-clicking inside the label''', '''        let mut buffer = Buffer::empty(area);
        composer.render(area, &mut buffer);
        let end = area.positions().find(|p| buffer[*p].symbol() == "]").unwrap();
        // Double-clicking inside the label''')
    change('bottom_pane/chat_composer/mouse_tests.rs', 'mouse(&mut composer, area, kind, x - 1, y);',
           'mouse(&mut composer, area, kind, end.x, end.y);')
    # Vim's rich-register snapshots contain adjacent image and paste markers.
    for suffix in ('linewise_rich_put_into_empty_composer', 'rich_paste_before', 'rich_register'):
        snap = f'bottom_pane/snapshots/codex_tui__bottom_pane__chat_composer__tests__vim_{suffix}.snap'
        if not (root/snap).is_file(): continue
        initial = patch.source(snap)
        rows = initial.splitlines()
        index = next(i for i,r in enumerate(rows) if '[Image #' in r)
        parts = rows[index][1:-1].rstrip().split('][Pasted')
        width = len(rows[index]) - 2
        for _ in parts[1:]:
            rows.pop(rows.index('"' + ' ' * width + '"', index))
        lines = [parts[0]+']'] + ['  [Pasted'+x+']' for x in parts[1:-1]] + ['  [Pasted'+parts[-1]]
        rows[index:index+1] = ['"' + line.ljust(width) + '"' for line in lines]
        change(snap, initial, '\n'.join(rows)+'\n')
    tile = 'transcript_image/composer.rs'
    change(tile, '''// Six columns by three rows is square with typical 8 × 16 pixel cells.
const WIDTH: u16 = 6;
const HEIGHT: u16 = 3;''', '''use crate::inline_media::Placement;

const WIDTH: u16 = 18;
const HEIGHT: u16 = 6;''')
    change(tile, 'struct TileStyle {','struct TileStyle {\n    inline: bool,')
    change(tile, 'type Tile = Option<Arc<TranscriptImage>>;', '''#[derive(Clone)]
enum PreviewTile {
    Native(Arc<TranscriptImage>),
    Inline(Placement),
}
type Tile = Option<PreviewTile>;''')
    change(tile, '    pub(crate) placements: RefCell<Vec<ImagePlacement>>,',
           '    pub(crate) placements: RefCell<Vec<ImagePlacement>>,\n    pub(crate) inline: RefCell<Vec<Placement>>,')
    change(tile, '        protocol: ImageProtocol,','        protocol: Option<ImageProtocol>,')
    change(tile, '        // Kitty can scale a nominal raster into its cell placement. Sixel needs physical pixels.',
           '''        let geometry = crate::inline_media::pdf_geometry();
        let (protocol, cell_size) = match geometry {
            Some(([w, h], cached)) => (
                if cached { ImageProtocol::Kitty } else { ImageProtocol::Sixel },
                Some((u32::from(w), u32::from(h))),
            ),
            None => (protocol?, cell_size),
        };''')
    change(tile, '        let style = TileStyle {', '        let style = TileStyle {\n            inline: geometry.is_some(),')
    change(tile, '            placements: RefCell::default(),','            placements: RefCell::default(),\n            inline: RefCell::default(),')
    change(tile, '        placements.clear();','        placements.clear();\n        let mut inline = self.inline.borrow_mut();\n        inline.clear();')
    change(tile, '                        .map(|preview| Arc::new(style.make_tile(&preview, size)));',
           '''                        .and_then(|preview| {
                            let image = style.make_tile(&preview, size);
                            if style.inline {
                                Placement::draft(image).map(PreviewTile::Inline)
                            } else {
                                Some(PreviewTile::Native(Arc::new(image)))
                            }
                        });''')
    change(tile, '            if let Some(image) = image {','''            if let Some(PreviewTile::Inline(view)) = image {
                inline.push(view.at(tile));
            } else if let Some(PreviewTile::Native(image)) = image {''')
    change(tile, '        let scale = width.div_ceil(384).max(height.div_ceil(160));',
           '''        if self.protocol == ImageProtocol::Sixel && width <= 576 && height <= 384 {
            return Some((width, height));
        }
        let scale = width.div_ceil(256).max(height.div_ceil(160));''')
    change(tile, '''            } else {
                Paragraph::new(attachment.placeholder.as_str())''', '''            } else if !self.style.inline || !loading.is_loading() {
                Paragraph::new(attachment.placeholder.as_str())''')
    change(tile, '        } else if hidden > 0 && u32::from(width) >= 2 + hidden.ilog10() {\n            2\n', '')
    change(tile, 'let (visible, hidden) = visible_thumbnails(width, count);',
           'let (visible, _) = visible_thumbnails(width, count);')
    change(tile, '    /// Reserve a blank row between any visible strip and the draft.',
           '    /// In narrow panes keep the editable references instead of an empty strip.')
    change(tile, '            HEIGHT + 1', '            HEIGHT')
    layout = 'bottom_pane/chat_composer/composer_layout.rs'
    change(layout, '        let input_height = [', '        let mut input_height = [')
    change('bottom_pane/chat_composer.rs', '            if state.scroll > 0 {',
           '''            if state.scroll > 1 || (state.scroll == 1 && (thumbnails.is_empty()
                || !self.draft.textarea.image_caption(textarea_rect.width))) {''')
    change('bottom_pane/textarea.rs', '        self.elements.push(TextElement { id, range });',
           '        self.wrap_cache.replace(None);\n        self.elements.push(TextElement { id, range });')
    change('bottom_pane/textarea.rs', '        let len_before = self.elements.len();',
           '        self.wrap_cache.replace(None);\n        let len_before = self.elements.len();')
    change(layout, '''        if thumbnails <= available.saturating_sub(basic) {
            available -= thumbnails;''', '''        // When the strip represents the leading references, let the editor
        // scroll just that row away. Moving back into it restores normal editing.
        let caption = u16::from(thumbnails > 0 && self.draft.textarea.image_caption(inner_width));
        if thumbnails - caption <= available.saturating_sub(basic) {
            input_height -= caption;
            available -= thumbnails - caption;''')
    patch_image_wrapping(patch)


def patch_image_wrapping(patch):
    # Use exactly the upstream width policy for captions and the editable tail.
    change = patch.change
    area = 'bottom_pane/textarea.rs'
    wrap = 'wrapping::wrapped_lines(display_text.as_ref(), width'
    width_arg = ', self.ambiguous_width'
    if wrap + width_arg + ')' not in patch.source(area):
        width_arg = ''
    change(area, wrap + width_arg + ')', 'self.draft_lines(&display_text, width)')
    change('bottom_pane/textarea.rs', '    /// Returns cached grapheme-safe visual ranges, including cursor-position sentinel bytes.',
           r'''    fn image_ranges(&self) -> impl Iterator<Item = &Range<usize>> {
        self.text_element_ranges().filter(|r| {
            self.text[r.start..r.end].strip_prefix("[Image #")
                .and_then(|s| s.strip_suffix(']'))
                .is_some_and(|s| s.parse::<usize>().is_ok())
        })
    }

    pub(super) fn image_caption(&self, width: u16) -> bool {
        let rows = self.wrapped_lines(width);
        let Some(next) = rows.get(1) else { return false };
        if self.cursor_pos < next.start || self.mouse_selection.is_some() {
            return false;
        }
        let mut pos = 0;
        for r in self.image_ranges() {
            if r.start != pos { break; }
            pos = r.end + usize::from(self.text.as_bytes().get(r.end) == Some(&b' '));
            if pos == next.start { return true; }
        }
        false
    }

    // Visual breaks only. Keep original UTF-8 offsets, undo and submitted text.
    fn draft_lines(&self, text: &str, width: u16) -> Vec<Range<usize>> {
        let mut images = self.image_ranges().peekable();
        let mut lines = Vec::new();
        let mut start = 0;
        while let Some(range) = images.next() {
            let end = range.end;
            let next = end + usize::from(text.as_bytes().get(end) == Some(&b' '));
            if text[next..].starts_with('\n') || images.peek().is_some_and(|r| r.start == next) {
                continue;
            }
            let mut rows = wrapping::wrapped_lines(&text[start..end], __WRAP_WIDTH__);
            if rows.len() > 1 && rows.last().is_some_and(|row| row.start == end - start) {
                rows.pop();
            }
            lines.extend(rows.into_iter().map(|r| r.start + start..r.end + start));
            start = next;
        }
        let tail = wrapping::wrapped_lines(&text[start..], __WRAP_WIDTH__);
        if start == 0 {
            return tail;
        }
        lines.extend(tail.into_iter().map(|r| r.start + start..r.end + start));
        lines
    }

    /// Returns cached grapheme-safe visual ranges, including cursor-position sentinel bytes.'''
           .replace('__WRAP_WIDTH__', 'width' + width_arg))


def patch_dispatch(patch, dispatch):
    name = 'app/event_dispatch.rs'
    command = [dispatch] if dispatch else [
        'cargo', 'run', '--quiet', '--locked', '--release', '--manifest-path',
        Path(__file__).resolve().parents[1] / 'launcher/Cargo.toml', '--bin', 'codex-dispatch']
    result = subprocess.run(command, input=patch.current(name), text=True, stdout=subprocess.PIPE)
    if result.returncode or not result.stdout:
        raise RuntimeError(f'Incompatible Codex source: {name}: document dispatch')
    patch.edits[name] = result.stdout


def patch_account_switch(patch):
    # Only the multi-view local TUI has the per-view draft and activity guards.
    if not (patch.root / 'app/thread_views.rs').exists():
        return
    change = patch.change
    patch.edits['app/account_switch.rs'] = Path(__file__).with_name('account_switch.rs').read_text()
    change('app.rs', 'mod exit_summary;', 'mod exit_summary;\npub(crate) mod account_switch;')
    change('slash_command.rs', '    Status,\n', '    Status,\n    Accounts,\n')
    change('slash_command.rs', '            SlashCommand::Status =>',
           '            SlashCommand::Accounts => "check remaining usage and switch logins",\n            SlashCommand::Status =>')
    change('slash_command.rs', '\n            | SlashCommand::Status\n',
           '\n            | SlashCommand::Status\n            | SlashCommand::Accounts\n')
    change('slash_command.rs', '            SlashCommand::Voice => true,',
           '''            SlashCommand::Accounts => std::env::var_os("CODEX_INLINE_LAUNCHER").is_some(),
            SlashCommand::Voice => true,''')
    change('chatwidget/slash_dispatch.rs', '            SlashCommand::Status => {',
           '''            SlashCommand::Accounts => self.app_event_tx.send(AppEvent::OpenAccounts),
            SlashCommand::Status => {''')
    change('chatwidget/slash_dispatch.rs', '            | SlashCommand::Status\n',
           '            | SlashCommand::Status\n            | SlashCommand::Accounts\n')
    change('chatwidget.rs', '    pub(crate) fn add_ps_output(&mut self) {',
           '''    pub(crate) fn account_switch_busy(&self) -> bool {
        self.is_user_turn_pending_or_running() || self.has_unsent_input()
            || !self.unified_exec_processes.is_empty() || self.has_pending_protected_request()
    }

    pub(crate) fn add_ps_output(&mut self) {''')
    change('chatwidget/turn_runtime.rs', '                self.notify(Notification::AgentTurnComplete {\n                    response: notification_response,',
           '''                if std::env::var_os("CODEX_INLINE_BALANCE").is_some()
                    && let Some(id) = self.thread_id()
                {
                    self.app_event_tx.send(AppEvent::BalanceAfterTurn(id));
                }
                self.notify(Notification::AgentTurnComplete {
                    response: notification_response,''')
    change('tui.rs', '    pub(crate) rdrop_pending: usize,',
           '''    pub(crate) account_read_pending: bool,
    pub(crate) balance_checked: Option<std::time::Instant>,
    pub(crate) switch_account: Option<(String, String, bool)>,
    pub(crate) rdrop_pending: usize,''')
    change('tui.rs', '            rdrop_pending: 0,',
           '''            account_read_pending: false,
            balance_checked: (std::env::var("CODEX_INLINE_BALANCE").as_deref() == Ok("resumed"))
                .then(std::time::Instant::now),
            switch_account: None,
            rdrop_pending: 0,''')
    change('app_event.rs', '    OpenDaemonMenu,', '''    OpenAccounts,
    BalanceAfterTurn(ThreadId),
    BalanceReady(ThreadId, String, String),
    AccountsLoaded(Option<ThreadId>, Option<Vec<crate::app::account_switch::AccountRow>>),
    SwitchAccount(ThreadId, String, std::time::Instant),
    OpenDaemonMenu,''')
    change('app/event_dispatch.rs', '            AppEvent::OpenDaemonMenu => {',
           '''            AppEvent::OpenAccounts => self.request_accounts(tui),
            AppEvent::BalanceAfterTurn(id) => self.balance_after_turn(tui, id),
            AppEvent::BalanceReady(id, turn, account) => {
                if self.chat_widget.last_turn_id() == Some(turn.as_str())
                    && self.ready_to_balance(tui, id)
                {
                    tui.switch_account = Some((account, id.to_string(), true));
                    return Ok(self.handle_exit_mode(app_server, ExitMode::ShutdownFirst).await);
                }
            }
            AppEvent::AccountsLoaded(id, rows) => self.show_accounts(tui, id, rows),
            AppEvent::SwitchAccount(id, account, checked) => {
                if let Some(reason) = self.switch_blocker(tui, Some(id)) {
                    self.chat_widget.add_warning_message(reason.into());
                } else if checked.elapsed() > Duration::from_secs(60) {
                    self.request_accounts(tui);
                } else {
                    tui.switch_account = Some((account, id.to_string(), false));
                    return Ok(self.handle_exit_mode(app_server, ExitMode::ShutdownFirst).await);
                }
            }
            AppEvent::OpenDaemonMenu => {''')
    change('app.rs', '    pub exit_reason: ExitReason,',
           '    pub switch_account: Option<(String, String, bool)>,\n    pub exit_reason: ExitReason,')
    change('app/startup.rs', '        info.archive_warnings = archive_warnings;',
           '''        info.archive_warnings = archive_warnings;
        info.switch_account = tui.switch_account.take();''')
    change('../../cli/src/main.rs', '    let update_action = exit_info.update_action;',
           '''    #[cfg(unix)]
    if !is_fatal && let Some((account, id, automatic)) = &exit_info.switch_account {
        use std::os::unix::process::CommandExt;
        let launcher = std::env::var_os("CODEX_INLINE_LAUNCHER")
            .ok_or_else(|| anyhow::anyhow!("Missing Codex launcher. Resume chat {id}."))?;
        eprintln!("Resuming {id} with {account}…");
        let mut next = std::process::Command::new(launcher);
        if *automatic {
            next.env("CODEX_INLINE_REBALANCE_TO", account);
        }
        let error = next
            .args(["--account", account, "resume", "--no-daemon", id])
            .exec();
        anyhow::bail!("Could not switch accounts. Run codex resume {id}. {error}");
    }
    let update_action = exit_info.update_action;''')


def patch_ssh_clipboard(patch):
    # Reuse the cancellable image worker and its bounded raw PNG reader. Never
    # open the server desktop on SSH, even if DISPLAY happens to be set.
    job = 'clipboard_paste/image_job.rs'
    if not (patch.root / job).is_file():
        return
    change = patch.change
    change('terminal_capabilities.rs', '''pub(crate) fn needs_image_paste_worker() -> bool {
    is_wsl_session()''', '''pub(crate) fn needs_image_paste_worker() -> bool {
    (cfg!(target_os = "linux") && is_ssh_session()) || is_wsl_session()''')
    # A Wayland clipboard reader may need to take focus momentarily. Keep
    # the worker's checks for a changed draft, thread, overlay or resume.
    change('chatwidget/clipboard.rs', '|| matches!(event, TuiEvent::FocusLost | TuiEvent::Resume)',
           '''|| matches!(event, TuiEvent::Resume)
            || (matches!(event, TuiEvent::FocusLost)
                && !crate::terminal_capabilities::is_ssh_session())''')
    change(job, 'let deadline = Instant::now() + TIMEOUT;', '''let ssh = crate::terminal_capabilities::is_ssh_session();
        let timeout = if ssh { Duration::from_secs(20) } else { TIMEOUT };
        let deadline = Instant::now() + timeout;''')
    change(job, 'frames.schedule_frame_in(TIMEOUT);', 'frames.schedule_frame_in(timeout);')
    change(job, '''let result = super::read_clipboard_images(active)
                    .and_then(|images| super::stage_images(images, own));
                #[cfg(target_os = "linux")]
                let result = result.or_else(|err| {
                    let png = super::try_wsl_clipboard_fallback(err, deadline, &cancel)?;
                    PastedImages::stage(png.as_slice(), ".png", own).map_err(PasteImageError::from)
                });''', '''let native = || super::read_clipboard_images(active)
                    .and_then(|images| super::stage_images(images, own));
                #[cfg(not(target_os = "linux"))]
                let result = native();
                #[cfg(target_os = "linux")]
                let result = {
                    let stage = |png: Vec<u8>| PastedImages::stage(png.as_slice(), ".png", own)
                        .map_err(PasteImageError::from);
                    if ssh {
                        ssh_png(deadline, &cancel).and_then(stage)
                    } else {
                        native().or_else(|err| {
                            super::try_wsl_clipboard_fallback(err, deadline, &cancel).and_then(stage)
                        })
                    }
                };''')
    patch.edits[job] += '''
#[cfg(target_os = "linux")]
fn ssh_png(deadline: Instant, cancel: &CancellationToken) -> Result<Vec<u8>, PasteImageError> {
    let home = std::env::var_os("HOME").ok_or_else(|| std::io::Error::other("missing HOME"))?;
    let mut command = tokio::process::Command::new(std::path::PathBuf::from(home).join(".local/bin/rscp"));
    command.arg("--clipboard-png");
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let png = runtime.block_on(super::wsl_image::read_command(
        command, deadline, cancel, super::MAX_PASTED_IMAGE_BYTES,
    ))?.ok_or_else(|| PasteImageError::ClipboardUnavailable(
        "check the ropen connection and the client clipboard tools".into(),
    ))?;
    let reader = image::ImageReader::with_format(std::io::Cursor::new(&png), image::ImageFormat::Png);
    reader.into_dimensions().map_err(|_| PasteImageError::NoImage(
        "copy a screenshot on the SSH client first".into(),
    ))?;
    Ok(png)
}
'''


def patch_drop_cache(patch):
    change = patch.change
    # Submitted images outlive their TempPath guards. Keep only SSH drops in
    # the receiver's session cache so cleanup never needs to scan /tmp.
    clipboard = 'clipboard_paste.rs'
    if 'struct PastedImages(' in patch.source(clipboard):
        change(clipboard, '        Ok(self.register(Self::stage(source, &suffix, Ok)?, source_path))',
               '''        let drop_dir = std::env::var_os("HOME")
            .map(|home| PathBuf::from(home).join(".cache/rdrop")
                .join(format!("session-{}", std::process::id())))
            .filter(|dir| source_path.parent() == Some(dir.as_path()));
        let copy = Self::stage_in(source, &suffix, Ok, drop_dir.unwrap_or_else(std::env::temp_dir))?;
        Ok(self.register(copy, source_path))''')
        change(clipboard, '        let (mut tmp, path) = Builder::new()',
               '''        Self::stage_in(source, suffix, own, std::env::temp_dir())
    }

    fn stage_in<T>(
        source: impl std::io::Read,
        suffix: &str,
        own: impl FnOnce(tempfile::TempPath) -> std::io::Result<T>,
        directory: PathBuf,
    ) -> std::io::Result<T> {
        let (mut tmp, path) = Builder::new()''')
        change(clipboard, '            .suffix(suffix)\n            .tempfile()?',
               '            .suffix(suffix)\n            .tempfile_in(directory)?')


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
    change('app_event.rs', '    OpenSidebarDocument {', """    RopenFailed(String),
    Rdrop(Option<ThreadId>, String, std::io::Result<std::process::Output>),
    OpenSidebarDocument {""")
    change('tui.rs', '    pub(crate) link_hover: link_pointer::LinkHover,',
           '    pub(crate) rdrop_pending: usize,\n    pub(crate) startup_drops: Vec<String>,\n    pub(crate) link_hover: link_pointer::LinkHover,')
    change('tui.rs', '            link_hover: link_pointer::LinkHover::default(),',
           '            rdrop_pending: 0,\n            startup_drops: Vec::new(),\n            link_hover: link_pointer::LinkHover::default(),')
    # Startup editing is deliberately local. Wait for the live composer before
    # fetching files, and require a fresh submit after attachments are visible.
    change('startup_draft_input.rs', '                    self.bottom_pane.handle_paste(text);',
           """                    if crate::app::App::is_drop_candidate(&text) {
                        tui.startup_drops.push(text);
                    } else {
                        self.bottom_pane.handle_paste(text);
                    }""")
    change('app/startup.rs', 'startup_draft.take_submission_intent() && !startup_session_cancelled;',
           'startup_draft.take_submission_intent() && !startup_session_cancelled && tui.startup_drops.is_empty();')
    change('app/startup.rs', '                        if terminal_color_probe_pending',
           """                        if pending_startup_draft.is_none() && !app.pending_startup_thread_start
                            && !tui.startup_drops.is_empty() && !app.reconnect.offline
                            && !app.chat_widget.has_pending_protected_request()
                            && !app.chat_widget.has_active_view()
                        {
                            for text in std::mem::take(&mut tui.startup_drops) {
                                app.paste_or_drop(tui, text);
                            }
                        }
                        if terminal_color_probe_pending""")
    change('app.rs', '                    self.chat_widget.handle_paste(pasted);',
           '                    self.paste_or_drop(tui, pasted);')
    change('app.rs', '        if self.guard_pending_paste_submission(tui, &event) {', '''        if tui.rdrop_pending > 0 && let TuiEvent::Key(key) = &event
            && (self.keymap.composer.submit.is_pressed(*key) || self.keymap.composer.queue.is_pressed(*key))
        {
            self.chat_widget.show_paste_pending();
            return Ok(AppRunControl::Continue);
        }
        if self.guard_pending_paste_submission(tui, &event) {''')
    change('chatwidget/interaction.rs', '    pub(crate) fn handle_paste(&mut self, text: String) {',
           """    pub(crate) fn handle_drop(&mut self, path: &str) {
        let Ok(quoted) = shlex::try_quote(path) else { return };
        let before = self.bottom_pane.composer_local_images().len();
        self.handle_paste(format!("{quoted} "));
        // Accepted images now have their own session copy. Keep document references.
        if self.bottom_pane.composer_local_images().len() > before {
            let _ = std::fs::remove_file(path);
        }
    }

    pub(crate) fn handle_paste(&mut self, text: String) {""")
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


def patch_terminal(patch):
    change = patch.change
    terminal = patch.source('custom_terminal.rs')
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

if __name__=='__main__': apply(*sys.argv[1:])
