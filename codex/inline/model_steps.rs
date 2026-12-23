//! The picker and keyboard navigation must agree on model order and eligibility.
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
            return models
                .into_iter()
                .filter_map(Self::side_model_preset)
                .collect();
        }
        // Keep catalog order within the regular models, after the quick auto modes.
        if !reserve {
            models.sort_by_key(|p| {
                if Self::is_auto_model(&p.model) {
                    Self::auto_model_order(&p.model)
                } else {
                    usize::MAX
                }
            });
        }
        models
    }

    pub(super) fn side_model_preset(mut preset: ModelPreset) -> Option<ModelPreset> {
        if preset
            .available_access_programs
            .as_ref()
            .is_some_and(|programs| programs.requires_daybreak())
        {
            return None;
        }
        let efforts = &mut preset.supported_reasoning_efforts;
        let had_choices = !efforts.is_empty();
        efforts.retain(|option| option.effort != ReasoningEffortConfig::Persistent);
        if preset.default_reasoning_effort == ReasoningEffortConfig::Persistent
            || (had_choices && efforts.is_empty())
        {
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
        let mut models = self.picker_models(self.model_catalog.try_list_models().ok()?);
        if direction == ReasoningShortcutDirection::Lower {
            models.reverse();
        }
        let index = models
            .iter()
            .position(|p| p.model == self.current_model())?;
        for model in models.into_iter().skip(index + 1) {
            let mut levels = reasoning_choices(&model).into_iter().filter(|effort| {
                !matches!(
                    effort,
                    ReasoningEffortConfig::Ultra | ReasoningEffortConfig::Persistent
                )
            });
            let edge = match direction {
                ReasoningShortcutDirection::Raise => levels.next(),
                ReasoningShortcutDirection::Lower => levels.next_back(),
            };
            if let Some(effort) = edge {
                return Some((model.model, effort));
            }
        }
        None
    }
}
