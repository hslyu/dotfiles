"""Side-chat model and reasoning menus."""


def patch_side_reasoning(patch):
    """Let /model edit only the current side chat's model and effort, even before its first turn."""
    selection = 'chatwidget/session_model_selection.rs'
    patch.change('slash_command.rs', 'SlashCommand::Copy\n                | SlashCommand::Archive',
        'SlashCommand::Model\n                | SlashCommand::Copy\n                | SlashCommand::Archive')
    patch.change('bottom_pane/slash_commands.rs', 'SlashCommand::Ide,\n                SlashCommand::Rename,',
        'SlashCommand::Model,\n                SlashCommand::Ide,\n                SlashCommand::Rename,')

    popup = 'chatwidget/model_popups.rs'
    patch.after('chatwidget.rs', 'mod model_popups;', 'mod model_steps;')
    patch.change(popup, '    fn auto_model_order(', '    pub(super) fn auto_model_order(')
    marker = '    pub(crate) fn open_model_popup_with_presets(&mut self, presets: Vec<ModelPreset>) {'
    patch.after(popup, marker, '        let presets = self.picker_models(presets);')
    patch.change(popup,
        '''        let presets: Vec<ModelPreset> = presets
            .into_iter()
            .filter(|preset| preset.show_in_picker)
            .collect();''',
        '''        if self.side_conversation_active() {
            self.open_all_models_popup_with_view_id(presets, MODEL_SELECTION_VIEW_ID);
            return;
        }''')
    patch.change(popup,
        '''        let (mut auto_presets, other_presets): (Vec<ModelPreset>, Vec<ModelPreset>) = presets
            .into_iter()
            .partition(|preset| Self::is_auto_model(&preset.model));''',
        '''        let mut auto_presets = presets;
        let split = auto_presets.partition_point(|p| Self::is_auto_model(&p.model));
        let other_presets = auto_presets.split_off(split);''')
    patch.change(popup, '        auto_presets.sort_by_key(|preset| Self::auto_model_order(&preset.model));\n',
        '')
    patch.change(popup, '        if self.provider_requires_session_selection() {',
        '''        if self.side_conversation_active() {
            header.push("Changes apply only to this side chat.".dim().into());
        } else if self.provider_requires_session_selection() {''')
    patch.change(selection, 'if self.provider_requires_session_selection() {',
        'if self.side_conversation_active() || self.provider_requires_session_selection() {')
    patch_model_shortcuts(patch)
    patch.before('chatwidget/model_command.rs', '    Ok(ModelCommand {',
        '''    let side_preset;
    let model = if chat.side_conversation_active() {
        if args.speed.is_some() {
            return Err("Side chats support model and reasoning changes only.".into());
        }
        side_preset = ChatWidget::side_model_preset(model.clone())
            .ok_or_else(|| format!("Model '{model_name}' is unavailable in side chats."))?;
        &side_preset
    } else {
        model
    };''')


def patch_model_shortcuts(patch):
    """Extend Alt+, and Alt+. across the models shown by /model."""
    shortcuts = 'chatwidget/reasoning_shortcuts.rs'
    patch.change(shortcuts, 'fn reasoning_choices(', 'pub(super) fn reasoning_choices(')
    patch.change(shortcuts, '        let Some(preset) = self.current_model_preset() else {',
        '''        let Some(preset) = self
            .model_catalog
            .models()
            .iter()
            .find(|p| p.model == current_model)
        else {''')
    patch.change(shortcuts, '            preset.default_reasoning_effort\n',
        '            preset.default_reasoning_effort.clone()\n')
    patch.change(shortcuts, '                .unwrap_or(preset.default_reasoning_effort)',
        '                .unwrap_or_else(|| preset.default_reasoning_effort.clone())')
    patch.change(shortcuts,
        '''
    fn current_model_preset(&self) -> Option<ModelPreset> {
        let current_model = self.current_model();
        self.model_catalog
            .try_list_models()
            .ok()?
            .into_iter()
            .find(|preset| preset.model == current_model)
    }
''',
        '')
    patch.before(shortcuts, 'use crossterm::event::KeyEvent;', 'use crossterm::event::KeyCode;')
    patch.change(shortcuts, '        let choices = reasoning_choices(&preset);',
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
    patch.change(shortcuts,
        '''        let Some(next_effort) =
            next_reasoning_effort(&choices, Some(current_effort.clone()), direction)
        else {''',
        '''        let next = next_reasoning_effort(&choices, Some(current_effort.clone()), direction);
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
    patch.change(shortcuts, plan,
        '''if self.side_conversation_active() {
            let select = self.select_session_model_action(current_model, Some(next_effort));
            select(&self.app_event_tx);
        } else '''
        + plan)
