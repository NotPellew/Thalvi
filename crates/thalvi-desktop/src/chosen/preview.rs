//! Audio keys can preview with an installed CPU model independently of dictation.

use std::sync::Arc;

use crate::chosen::Preload;
use crate::config::DesktopConfig;
use crate::device::Step;
use crate::entries::LiveKind;
use crate::hold::Action;
use crate::local::{LocalRecognizer, ModelSource};
use crate::metrics::Metrics;
use crate::models::{CatalogSpeech, ModelStore};
use crate::phrases::WordList;
use crate::recognizer::RecognizerError;
use crate::transducer::{SpeechChoice, Transducer, TransducerFiles};

pub(super) struct Installed {
    files: TransducerFiles,
    phrases: WordList,
}

impl ModelSource for Installed {
    type Model = Transducer;

    async fn load(&self, _: impl Fn(Step) + Send + Sync) -> Result<Transducer, RecognizerError> {
        let files = self.files.clone();
        let phrases = self.phrases.clone();
        tokio::task::spawn_blocking(move || Transducer::load(&files, &phrases))
            .await
            .map_err(|_| RecognizerError::said("The preview model could not be loaded."))?
            .map_err(|error| RecognizerError::said(error.to_string()))
    }
}

fn wanted(config: &DesktopConfig) -> bool {
    config.overlay.show
        && config.overlay.draft
        && config.keys.iter().any(|key| key.action == Action::Audio)
        && !matches!(
            config.stt.entries.active_live().kind,
            LiveKind::OnDevice(SpeechChoice::Catalog(_) | SpeechChoice::Folder(_))
        )
}

async fn installed(config: &DesktopConfig, store: &ModelStore) -> Option<CatalogSpeech> {
    if !wanted(config) {
        return None;
    }
    for entry in config.stt.entries.live() {
        if let LiveKind::OnDevice(SpeechChoice::Catalog(model)) = entry.kind
            && store.is_cached(&model.assets()).await
        {
            return Some(model);
        }
    }
    None
}

pub(super) async fn sync(
    current: &mut Option<Arc<LocalRecognizer<Installed>>>,
    config: &DesktopConfig,
    store: &ModelStore,
    metrics: &Metrics,
) {
    if !wanted(config) {
        *current = None;
        return;
    }
    if current.is_some() {
        return;
    }
    let Some(model) = installed(config, store).await else {
        *current = None;
        return;
    };
    let assets = model.assets();
    let source = Installed {
        files: TransducerFiles {
            encoder: store.path(&assets.encoder),
            decoder: store.path(&assets.decoder),
            joiner: store.path(&assets.joiner),
            tokens: store.path(&assets.tokens),
        },
        phrases: config.stt.phrases.clone(),
    };
    let recognizer = Arc::new(LocalRecognizer::new(
        source,
        model.name(),
        model.title(),
        metrics.clone(),
    ));
    let warming = Arc::clone(&recognizer);
    tokio::spawn(async move {
        let _ = warming.load().await;
    });
    *current = Some(recognizer);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ModelFiles;
    use serde_json::json;
    use std::fs;

    #[tokio::test]
    async fn audio_keys_can_use_an_installed_model_while_dictation_stays_on_the_server() {
        let dir = std::env::temp_dir().join(format!("thalvi-preview-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        let store = ModelStore::in_dir(&dir);
        let model = CatalogSpeech::ParakeetTdtV3;
        let config = |action: &str, show: bool, draft: bool, server: bool| {
            DesktopConfig::from_json_str(&json!({
                "keys":[{"key":"F10","action":action,"mode":"hold"}],
                "overlay":{"show":show,"draft":draft},
                "stt":{"entries":[
                    {"kind":"realtime","id":"r","name":"Server","active":server,
                     "model":"test","address":"ws://127.0.0.1:1"},
                    {"kind":"on_device","id":"l","name":"Local","active":!server,"model":model.name()}
                ]}
            }).to_string()).unwrap()
        };
        let audio = config("audio", true, true, true);
        assert_eq!(installed(&audio, &store).await, None);
        for asset in model.assets().files() {
            fs::File::create(store.path(&asset))
                .unwrap()
                .set_len(asset.size)
                .unwrap();
        }
        for (action, show, draft, server, expected) in [
            ("audio", true, true, true, Some(model)),
            ("dictate", true, true, true, None),
            ("audio", false, true, true, None),
            ("audio", true, false, true, None),
            ("audio", true, true, false, None),
        ] {
            let config = config(action, show, draft, server);
            assert_eq!(
                installed(&config, &store).await,
                expected,
                "{action}, show={show}, draft={draft}, server={server}"
            );
        }
        fs::remove_file(store.path(&model.assets().tokens)).unwrap();
        assert_eq!(installed(&audio, &store).await, None);
        fs::remove_dir_all(dir).unwrap();
    }
}
