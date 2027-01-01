//! Owns the on-device model switch in flight: the latest choice, which replaces any earlier one.

use std::sync::Mutex;

use serde::Serialize;

use thalvi_desktop::sync::locked;

/// A model chosen for an on-device entry while it downloads or its folder is checked; the entry
/// keeps its saved model until then.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PendingModel {
    pub id: String,
    pub name: String,
}

/// The one switch in flight.
#[derive(Default)]
pub struct ModelSwitch(Mutex<Option<PendingModel>>);

impl ModelSwitch {
    /// Makes `choice` the switch in flight, or none for a choice of the model in use; returns the
    /// switch it replaced.
    pub fn choose(&self, choice: Option<PendingModel>) -> Option<PendingModel> {
        std::mem::replace(&mut *locked(&self.0), choice)
    }

    /// Ends `choice` and says whether it was still the latest, so only the latest choice is saved.
    pub fn settle(&self, choice: &PendingModel) -> bool {
        locked(&self.0)
            .take_if(|pending| pending == choice)
            .is_some()
    }

    /// The switch in flight, for a Settings window opened while it runs.
    pub fn pending(&self) -> Option<PendingModel> {
        locked(&self.0).clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pick(name: &str) -> PendingModel {
        PendingModel {
            id: "on-device".to_owned(),
            name: name.to_owned(),
        }
    }

    #[test]
    fn only_the_latest_choice_is_saved_and_choosing_the_model_in_use_drops_the_one_in_flight() {
        let switch = ModelSwitch::default();
        assert_eq!(switch.choose(Some(pick("parakeet_tdt_v3"))), None);
        assert_eq!(
            switch.choose(Some(pick("unified_160ms"))),
            Some(pick("parakeet_tdt_v3")),
            "the earlier download is named so it can be stopped"
        );
        assert_eq!(switch.pending(), Some(pick("unified_160ms")));
        assert!(
            !switch.settle(&pick("parakeet_tdt_v3")),
            "a replaced choice is not saved"
        );
        assert!(switch.settle(&pick("unified_160ms")));
        assert!(
            !switch.settle(&pick("unified_160ms")),
            "a choice is saved once"
        );
        assert_eq!(switch.pending(), None);

        switch.choose(Some(pick("parakeet_tdt_v3")));
        assert_eq!(switch.choose(None), Some(pick("parakeet_tdt_v3")));
        assert!(!switch.settle(&pick("parakeet_tdt_v3")));
        assert_eq!(switch.pending(), None);
    }
}
