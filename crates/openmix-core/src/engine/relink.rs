use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use crate::preflight::{MediaField, ProtectedRoute, RelinkEdit, RelinkError};
use crate::{CommandOutcome, InputSourceConfig, StudioEngine};

use super::{Before, Tx};

impl StudioEngine {
    /// Atomically apply validated path substitutions without rebuilding the show.
    /// Call from the single-writer context that controls mixes and outputs.
    pub fn relink_media(&mut self, edits: &[RelinkEdit]) -> Result<CommandOutcome, RelinkError> {
        let mut staged = BTreeMap::new();
        let mut seen = BTreeSet::new();
        for edit in edits {
            let id = edit.target.input;
            let original = self.state.input_by_id(id).ok_or(RelinkError::Stale)?;
            if !staged.contains_key(&id) && self.state.input_feeds_output(id) {
                return Err(RelinkError::Protected(
                    ProtectedRoute::ProgramTransitionOrOverlay,
                ));
            }
            if !seen.insert(&edit.target) || edit.expected_input.id != id {
                return Err(RelinkError::Stale);
            }
            if edit.replacement.trim().is_empty() {
                return Err(RelinkError::InvalidReplacement);
            }
            let (expected, source, fields) = match staged.entry(id) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    if original.source != edit.expected_input.source
                        || (matches!(original.source, InputSourceConfig::Title { .. })
                            && original.dynamic_fields != edit.expected_input.dynamic_fields)
                    {
                        return Err(RelinkError::Stale);
                    }
                    entry.insert((
                        &edit.expected_input,
                        original.source.clone(),
                        original.dynamic_fields.clone(),
                    ))
                }
            };
            if !Arc::ptr_eq(expected, &edit.expected_input) {
                return Err(RelinkError::Stale);
            }
            match (&edit.target.field, source) {
                (
                    MediaField::Source,
                    InputSourceConfig::VideoFile { path }
                    | InputSourceConfig::Image { path }
                    | InputSourceConfig::AudioFile { path }
                    | InputSourceConfig::ImageSequence {
                        directory: path, ..
                    }
                    | InputSourceConfig::Title {
                        template_path: path,
                    },
                ) => path.clone_from(&edit.replacement),
                (MediaField::PlaylistEntry(index), InputSourceConfig::Playlist { items, .. }) => {
                    items
                        .get_mut(*index)
                        .ok_or(RelinkError::Stale)?
                        .path
                        .clone_from(&edit.replacement);
                }
                (MediaField::TitleImage(name), InputSourceConfig::Title { .. }) => {
                    if original.dynamic_fields.image.get(name) != edit.expected_override.as_ref() {
                        return Err(RelinkError::Stale);
                    }
                    fields.image.insert(name.clone(), edit.replacement.clone());
                }
                _ => return Err(RelinkError::Stale),
            }
        }

        let before = Before::capture(&self.state);
        let mut tx = Tx::default();
        for (id, (_, source, fields)) in staged {
            self.update_input_config(id, &mut tx, |input| {
                input.source = source;
                input.dynamic_fields = fields;
            })
            .expect("the single writer already verified every input");
        }
        Ok(self.commit(tx, &before))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CoreCommand, InputCategory, InputId, MixId, ProductionSettings};

    fn add(engine: &mut StudioEngine, path: &str) -> RelinkEdit {
        let id = InputId::new();
        let source = InputSourceConfig::VideoFile { path: path.into() };
        engine
            .apply(CoreCommand::AddInput {
                id: Some(id),
                title: "Original name".into(),
                short_title: Some("Original".into()),
                category: InputCategory::Blue,
                source: source.clone(),
                insert_at: None,
                auto_assign_bus: false,
            })
            .unwrap();
        RelinkEdit {
            target: crate::preflight::MediaTarget {
                input: id,
                field: MediaField::Source,
            },
            expected_input: engine
                .state()
                .inputs
                .iter()
                .find(|input| input.id == id)
                .unwrap()
                .clone(),
            expected_override: None,
            replacement: "replacement.mov".into(),
        }
    }

    #[test]
    fn replaces_paths_only_and_commits_one_revision() {
        let mut engine = StudioEngine::new(ProductionSettings::default());
        let first = add(&mut engine, "lost.mov");
        let second = add(&mut engine, "also-lost.mov");
        engine.apply(CoreCommand::MarkPresetSaved).unwrap();
        let before = engine.snapshot();
        let outcome = engine
            .relink_media(&[first.clone(), second.clone()])
            .unwrap();
        assert_eq!(outcome.revision, before.revision + 1);
        assert!(engine.state().preset_dirty);
        for edit in [first, second] {
            let mut expected = before.input_by_id(edit.target.input).unwrap().clone();
            expected.source = InputSourceConfig::VideoFile {
                path: edit.replacement,
            };
            assert_eq!(
                *engine.state().input_by_id(edit.target.input).unwrap(),
                expected
            );
        }
    }

    #[test]
    fn stale_or_protected_edit_leaves_whole_batch_unchanged() {
        let mut engine = StudioEngine::new(ProductionSettings::default());
        let first = add(&mut engine, "a.mov");
        let second = add(&mut engine, "b.mov");
        let before = engine.snapshot();
        let mut stale = second.clone();
        Arc::make_mut(&mut stale.expected_input).source = InputSourceConfig::VideoFile {
            path: "stale.mov".into(),
        };
        assert_eq!(
            engine.relink_media(&[first.clone(), stale]),
            Err(RelinkError::Stale)
        );
        assert_eq!(engine.snapshot(), before);

        engine.state.mixes[MixId::Main.index()].program = Some(second.target.input);
        let on_air = engine.snapshot();
        assert_eq!(
            engine.relink_media(&[first, second]),
            Err(RelinkError::Protected(
                ProtectedRoute::ProgramTransitionOrOverlay
            ))
        );
        assert_eq!(engine.snapshot(), on_air);
    }
}
