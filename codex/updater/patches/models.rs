//! Side-chat model and reasoning menus.
use super::{Patch, Result};

pub(super) fn side_reasoning(p: &mut Patch) -> Result<()> {
    // Let /model edit only the current side chat's model and effort, even before its first turn.
    let selection = "chatwidget/session_model_selection.rs";
    edits! { p;
        change "slash_command.rs", "SlashCommand::Copy\n                | SlashCommand::Archive" =>
            r#"SlashCommand::Model
                | SlashCommand::Copy
                | SlashCommand::Archive"#;
        change "bottom_pane/slash_commands.rs", "SlashCommand::Ide,\n                SlashCommand::Rename," =>
            r#"SlashCommand::Model,
                SlashCommand::Ide,
                SlashCommand::Rename,"#;
    }
    let popup = "chatwidget/model_popups.rs";
    edits! { p;
        after "chatwidget.rs", "mod model_popups;" => "mod model_steps;";
        change popup, "    fn auto_model_order(" => "    pub(super) fn auto_model_order(";
    }
    let marker = "    pub(crate) fn open_model_popup_with_presets(&mut self, presets: Vec<ModelPreset>) {";
    p.after(popup, marker, "        let presets = self.picker_models(presets);")?;
    edits! { p;
        change popup, r#"        let presets: Vec<ModelPreset> = presets
            .into_iter()
            .filter(|preset| preset.show_in_picker)
            .collect();"# =>
            r#"        if self.side_conversation_active() {
            self.open_all_models_popup_with_view_id(presets, MODEL_SELECTION_VIEW_ID);
            return;
        }"#;
        change popup, r#"        let (mut auto_presets, other_presets): (Vec<ModelPreset>, Vec<ModelPreset>) = presets
            .into_iter()
            .partition(|preset| Self::is_auto_model(&preset.model));"# =>
            r#"        let mut auto_presets = presets;
        let split = auto_presets.partition_point(|p| Self::is_auto_model(&p.model));
        let other_presets = auto_presets.split_off(split);"#;
        change popup, "        auto_presets.sort_by_key(|preset| Self::auto_model_order(&preset.model));\n" => "";
        change popup, "        if self.provider_requires_session_selection() {" =>
            r#"        if self.side_conversation_active() {
            header.push("Changes apply only to this side chat.".dim().into());
        } else if self.provider_requires_session_selection() {"#;
        change selection, "if self.provider_requires_session_selection() {" =>
            "if self.side_conversation_active() || self.provider_requires_session_selection() {";
    }
    model_shortcuts(p)?;
    edits! { p;
        before "chatwidget/model_command.rs", "    Ok(ModelCommand {" =>
            r#"    let side_preset;
    let model = if chat.side_conversation_active() {
        if args.speed.is_some() {
            return Err("Side chats support model and reasoning changes only.".into());
        }
        side_preset = ChatWidget::side_model_preset(model.clone())
            .ok_or_else(|| format!("Model '{model_name}' is unavailable in side chats."))?;
        &side_preset
    } else {
        model
    };"#;
    }
    Ok(())
}

pub(super) fn model_shortcuts(p: &mut Patch) -> Result<()> {
    // Extend Alt+, and Alt+. across the models shown by /model.
    let shortcuts = "chatwidget/reasoning_shortcuts.rs";
    edits! { p;
        change shortcuts, "fn reasoning_choices(" => "pub(super) fn reasoning_choices(";
        change shortcuts, "        let Some(preset) = self.current_model_preset() else {" =>
            r#"        let Some(preset) = self
            .model_catalog
            .models()
            .iter()
            .find(|p| p.model == current_model)
        else {"#;
        change shortcuts, "            preset.default_reasoning_effort\n" =>
            "            preset.default_reasoning_effort.clone()\n";
        change shortcuts, "                .unwrap_or(preset.default_reasoning_effort)" =>
            "                .unwrap_or_else(|| preset.default_reasoning_effort.clone())";
        change shortcuts, r#"
    fn current_model_preset(&self) -> Option<ModelPreset> {
        let current_model = self.current_model();
        self.model_catalog
            .try_list_models()
            .ok()?
            .into_iter()
            .find(|preset| preset.model == current_model)
    }
"# =>
            "";
        before shortcuts, "use crossterm::event::KeyEvent;" => "use crossterm::event::KeyCode;";
        change shortcuts, "        let choices = reasoning_choices(&preset);" =>
            r#"        let step_models = [',', '.']
            .into_iter()
            .any(|key| crate::key_hint::alt(KeyCode::Char(key)).is_press(key_event));
        let mut choices = reasoning_choices(preset);
        if self.side_conversation_active()
            || (step_models
                && self.effective_reasoning_effort() != Some(ReasoningEffortConfig::Persistent))
        {
            choices.retain(|effort| *effort != ReasoningEffortConfig::Persistent);
        }"#;
        change shortcuts, r#"        let Some(next_effort) =
            next_reasoning_effort(&choices, Some(current_effort.clone()), direction)
        else {"# =>
            r#"        let next = next_reasoning_effort(&choices, Some(current_effort.clone()), direction);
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
        let Some(next_effort) = next else {"#;
    }
    let plan = "if self.collaboration_modes_enabled() && self.active_mode_kind() == ModeKind::Plan {";
    p.change(
        shortcuts,
        plan,
        &[
            r#"if self.side_conversation_active() {
            let select = self.select_session_model_action(current_model, Some(next_effort));
            select(&self.app_event_tx);
        } else "#,
            plan,
        ]
        .concat(),
    )?;
    Ok(())
}
