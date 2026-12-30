//! The picker and shortcuts share eligibility, but shortcuts rank Astra by version.
mod astra;

use super::ChatWidget;
use super::reasoning_shortcuts::ReasoningShortcutDirection;
use super::reasoning_shortcuts::reasoning_choices;
use codex_protocol::openai_models::ModelPreset;
use codex_protocol::openai_models::ReasoningEffort as ReasoningEffortConfig;

impl ChatWidget {
    pub(super) fn picker_models(&self, mut models: Vec<ModelPreset>) -> Vec<ModelPreset> {
        // Reserve borrows metadata from a normal model, even if it is hidden.
        let reserve = self.restrict_model_picker_to_luna_reserve();
        if !reserve {
            models.retain(|p| p.show_in_picker);
        }
        if self.side_conversation_active() {
            return models.into_iter().filter_map(Self::side_model_preset).collect();
        }
        // Keep catalog order within the regular models, after the quick auto modes.
        if !reserve {
            models.sort_by_key(|p| self.picker_order(&p.model));
        }
        models
    }

    fn picker_order(&self, model: &str) -> usize {
        if !self.side_conversation_active() && Self::is_auto_model(model) {
            Self::auto_model_order(model)
        } else {
            usize::MAX
        }
    }

    fn side_model_available(preset: &ModelPreset) -> bool {
        if preset
            .available_access_programs
            .as_ref()
            .is_some_and(|programs| programs.requires_daybreak())
        {
            return false;
        }
        match preset.supported_reasoning_efforts.as_slice() {
            [] => preset.default_reasoning_effort != ReasoningEffortConfig::Persistent,
            levels => levels.iter().any(|opt| opt.effort != ReasoningEffortConfig::Persistent),
        }
    }

    pub(super) fn side_model_preset(mut preset: ModelPreset) -> Option<ModelPreset> {
        if !Self::side_model_available(&preset) {
            return None;
        }
        let efforts = &mut preset.supported_reasoning_efforts;
        efforts.retain(|option| option.effort != ReasoningEffortConfig::Persistent);
        if preset.default_reasoning_effort == ReasoningEffortConfig::Persistent {
            preset.default_reasoning_effort = efforts
                .iter()
                .min_by_key(|option| option.effort != ReasoningEffortConfig::Medium)?
                .effort
                .clone();
        }
        Some(preset)
    }

    pub(super) fn adjacent_model_step(
        &self,
        direction: ReasoningShortcutDirection,
    ) -> Option<(String, ReasoningEffortConfig)> {
        if self.restrict_model_picker_to_luna_reserve() || self.model_picker_unavailable().is_some()
        {
            return None;
        }
        let side = self.side_conversation_active();
        let mut models: Vec<_> = self
            .model_catalog
            .models()
            .iter()
            .filter(|p| p.show_in_picker && (!side || Self::side_model_available(p)))
            .collect();
        // Keep other models in picker order, then step through Astra oldest to newest.
        models.sort_by_cached_key(|p| (self.picker_order(&p.model), astra::version(&p.model)));
        if direction == ReasoningShortcutDirection::Lower {
            models.reverse();
        }
        let current = self.current_model();
        let index = models.iter().position(|p| p.model == current)?;
        for model in models.into_iter().skip(index + 1) {
            let mut levels = reasoning_choices(model).into_iter().filter(|effort| {
                !matches!(effort, ReasoningEffortConfig::Ultra | ReasoningEffortConfig::Persistent)
            });
            let edge = match direction {
                ReasoningShortcutDirection::Raise => levels.next(),
                ReasoningShortcutDirection::Lower => levels.next_back(),
            };
            if let Some(effort) = edge {
                return Some((model.model.clone(), effort));
            }
        }
        None
    }
}

#[cfg(test)]
#[tokio::test]
async fn astra_shortcuts_stop_at_the_top_and_reverse_across_versions() {
    use super::tests::helpers::{make_chatwidget_manual_with_sender, set_test_model_catalog};
    use ReasoningEffortConfig::{Low, Max, Persistent, Ultra};
    use ReasoningShortcutDirection::{Lower, Raise};
    use codex_protocol::openai_models::ReasoningEffortPreset;

    let (mut chat, _tx, _rx, _ops) = make_chatwidget_manual_with_sender().await;
    let mut preset = chat.model_catalog.models()[0].clone();
    preset.available_access_programs = None;
    preset.supported_reasoning_efforts = [Low, Max, Ultra, Persistent]
        .into_iter()
        .map(|effort| ReasoningEffortPreset { effort, description: String::new() })
        .collect();
    let newer = "gpt-6.3-astra";
    let older = "gpt-6.2-astra";
    let models = [newer, "gpt-6.2-sol", older, "gpt-6.4-astra"]
        .into_iter()
        .map(|slug| ModelPreset {
            model: slug.into(),
            show_in_picker: slug != "gpt-6.4-astra",
            ..preset.clone()
        })
        .collect();
    set_test_model_catalog(&mut chat, models);
    for side in [false, true] {
        chat.set_side_conversation_active(side);
        chat.set_model(newer);
        assert_eq!(chat.adjacent_model_step(Raise), None);
        assert_eq!(chat.adjacent_model_step(Lower), Some((older.into(), Max)));
        chat.set_model(older);
        assert_eq!(chat.adjacent_model_step(Raise), Some((newer.into(), Low)));
    }
}
