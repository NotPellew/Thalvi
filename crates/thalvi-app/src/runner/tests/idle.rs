//! Tests of freeing the models' memory after an idle time, on a real local recognizer with a fake model.

use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use thalvi_desktop::audio::InputGate;
use thalvi_desktop::chosen::Preload;
use thalvi_desktop::config::DesktopConfig;
use thalvi_desktop::delivery::Delivery;
use thalvi_desktop::device::{Device, Fallback, Step};
use thalvi_desktop::draft::Drafts;
use thalvi_desktop::engine::fakes::{FakeCuePlayer, FakeWake, FrameFeed};
use thalvi_desktop::frame::{FRAME_SAMPLES, Frame};
use thalvi_desktop::history::Store as History;
use thalvi_desktop::hold::HoldInput;
use thalvi_desktop::local::{
    LocalRecognizer, LocalSession, ModelSource, SpeechModel, SpeechStream,
};
use thalvi_desktop::metrics::{Metrics, RecordKinds, Recorder};
use thalvi_desktop::recognizer::{Recognizer, RecognizerError, RecognizerEvent};
use thalvi_desktop::secondary::client::ProviderClient;
use tokio::sync::{Semaphore, watch};
use tokio::task::LocalSet;

use super::*;
use crate::status::{Failure, Status};

/// Ten seconds short of the idle time.
const NEARLY: Duration = Duration::from_secs(5 * 60 - 10);

/// What the model's own thread did.
#[derive(Clone, Default)]
struct Heard {
    /// The first sample of each frame, in order.
    frames: Arc<Mutex<Vec<i16>>>,
    /// The recognitions that ended, each after it handed over its final.
    ended: Arc<AtomicUsize>,
}

/// Loads once the test allows it.
struct Allowed {
    loads: Arc<Semaphore>,
    heard: Heard,
}

struct Model {
    heard: Heard,
    /// Weights in blocks too small for the allocator to map each on its own, as a real model's are.
    _weights: Vec<Vec<u8>>,
}

const WEIGHT: usize = 64 * 1024;
const WEIGHTS: usize = 1024;

struct Stream(Heard);

impl ModelSource for Allowed {
    type Model = Model;

    async fn load(&self, _: impl Fn(Step) + Send + Sync) -> Result<Model, RecognizerError> {
        self.loads.acquire().await.unwrap().forget();
        Ok(Model {
            heard: self.heard.clone(),
            _weights: (0..WEIGHTS).map(|_| vec![1; WEIGHT]).collect(),
        })
    }
}

impl SpeechModel for Model {
    type Stream = Stream;

    fn device(&self) -> Device {
        Device::Cpu(Fallback::CpuModel)
    }

    fn stream(&self) -> Stream {
        Stream(self.heard.clone())
    }
}

impl SpeechStream for Stream {
    fn accept(&mut self, frames: &[Frame]) -> Result<Vec<RecognizerEvent>, RecognizerError> {
        self.0
            .frames
            .lock()
            .unwrap()
            .extend(frames.iter().map(|frame| frame[0]));
        Ok(Vec::new())
    }

    fn end_input(&mut self) -> Result<Vec<RecognizerEvent>, RecognizerError> {
        Ok(vec![RecognizerEvent::Final("Hello".into())])
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.0.ended.fetch_add(1, Ordering::SeqCst);
    }
}

struct Shared(Arc<LocalRecognizer<Allowed>>);

impl Recognizer for Shared {
    type Session = LocalSession;

    fn connect(&self) -> impl Future<Output = Result<LocalSession, RecognizerError>> + Send {
        self.0.connect()
    }

    fn loading(&self) -> Option<watch::Receiver<Step>> {
        Recognizer::loading(&*self.0)
    }

    fn unload(&self) -> bool {
        self.0.unload()
    }
}

struct IdleLab {
    local: Arc<LocalRecognizer<Allowed>>,
    feed: Rc<RefCell<Option<FrameFeed>>>,
    recorder: RefCell<Option<Recorder>>,
}

impl Rig for IdleLab {
    type Recognizer = Shared;
    type Wake = FakeWake;
    type Cues = FakeCuePlayer;
    type Input = LabMic;
    type Host = TestHost;

    fn load(
        &self,
        _: &DesktopConfig,
        _: &InputGate,
        _: &Arc<Publisher>,
    ) -> impl Future<Output = Result<Loaded<Self>, Failure>> {
        std::future::ready(Ok(Loaded {
            recognizer: Shared(Arc::clone(&self.local)),
            wake: FakeWake::new().0,
            cues: FakeCuePlayer::new().0,
            recorder: self.recorder.borrow_mut().take().unwrap(),
            http: ProviderClient::new().unwrap(),
            chat: None,
            local: Some(Arc::clone(&self.local) as Arc<dyn Preload>),
        }))
    }

    fn input(&self, gate: InputGate, selected: Option<String>, _: Metrics) -> LabMic {
        LabMic {
            gate,
            opens: Rc::default(),
            missing: Rc::default(),
            selected,
            active: None,
            feed: Rc::clone(&self.feed),
            cancel_on_audio_error: None,
            held_open: Rc::default(),
        }
    }
}

/// The runner with an idle time of five minutes, and the test's side of all it uses.
struct Idle {
    link: EngineLink,
    key: HoldInput,
    status: watch::Receiver<Status>,
    local: Arc<LocalRecognizer<Allowed>>,
    loads: Arc<Semaphore>,
    heard: Heard,
    pasted: Arc<Mutex<Vec<String>>>,
    feed: Rc<RefCell<Option<FrameFeed>>>,
    running: tokio::task::JoinHandle<()>,
}

impl Idle {
    /// Runs in the current [`LocalSet`]; the first load may end at once.
    fn start(recorder: Recorder) -> Self {
        let heard = Heard::default();
        let loads = Arc::new(Semaphore::new(1));
        let local = Arc::new(LocalRecognizer::new(
            Allowed {
                loads: Arc::clone(&loads),
                heard: heard.clone(),
            },
            "fake",
            "Fake",
            recorder.metrics(),
        ));
        let config = DesktopConfig::from_json_str(
            r#"{"stt":{"unload_after_minutes":5},"history":{"enabled":false}}"#,
        )
        .unwrap();
        let (link, ends, _) = EngineLink::wire(&config, false);
        let host = TestHost::default();
        let pasted = Arc::clone(&host.1);
        let feed = Rc::new(RefCell::new(None));
        let running = tokio::task::spawn_local(ends.run(
            config,
            false,
            IdleLab {
                local: Arc::clone(&local),
                feed: Rc::clone(&feed),
                recorder: RefCell::new(Some(recorder)),
            },
            Arc::new(Delivery::new(host)),
            Arc::new(History::at("unused-idle")),
            Arc::new(Drafts::default()),
        ));
        Self {
            status: link.status_updates(),
            key: link.hold_input(),
            link,
            local,
            loads,
            heard,
            pasted,
            feed,
            running,
        }
    }

    fn loaded(&self) -> bool {
        self.local.device().is_some()
    }

    fn say(&self, sample: i16) {
        self.feed
            .borrow()
            .as_ref()
            .expect("the microphone is open")
            .send([sample; FRAME_SAMPLES]);
    }

    async fn shows(&mut self, what: &str, wanted: impl Fn(&Status) -> bool) {
        status_until(&mut self.status, what, wanted).await;
    }

    /// Waits for the model's own thread without letting the paused clock run past what waits for it.
    async fn model(&self, what: &str, done: impl Fn(&Heard) -> bool) {
        let started = std::time::Instant::now();
        while !done(&self.heard) {
            assert!(started.elapsed() < WAIT, "the model did not {what}");
            std::thread::yield_now();
            tokio::task::yield_now().await;
        }
    }

    async fn hears(&self, samples: &[i16]) {
        self.model("hear the words", |heard| {
            heard.frames.lock().unwrap().starts_with(samples)
        })
        .await;
    }

    /// Releases a hold that has been heard, and waits for its paste.
    async fn release(&mut self, pastes: usize) {
        tokio::time::advance(thalvi_desktop::engine::MIN_HOLD).await;
        self.key.set(false);
        self.model("give its final", |heard| {
            heard.ended.load(Ordering::SeqCst) == pastes
        })
        .await;
        pump_until("the hold was not pasted", || {
            self.pasted.lock().unwrap().len() == pastes
        })
        .await;
        self.shows("the delivery was not shown", |shown| {
            matches!(shown, Status::Done { .. })
        })
        .await;
    }

    async fn quit(self) {
        self.link.send(Control::Quit);
        self.running.await.unwrap();
    }
}

/// Asserts that the metrics tell of one unload, which gave the memory back, and then one wait for the reload.
fn assert_unload_and_reload(metrics: &str) {
    let events: Vec<Value> = metrics
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|line| {
            [Event::ModelUnload.name(), Event::ReloadWait.name()]
                .iter()
                .any(|name| line["event"] == *name)
        })
        .collect();
    let [unload, wait] = events.as_slice() else {
        panic!("one unload and one reload: {events:?}");
    };
    assert_eq!(unload["event"], Event::ModelUnload.name());
    for event in [unload, wait] {
        assert_eq!(event["outcome"], "ok", "{event}");
        assert_eq!(event["model"], "fake", "{event}");
    }
    let memory = |when: &str| unload[when].as_u64().unwrap();
    assert!(
        memory("memory_before_bytes")
            > memory("memory_after_bytes") + (WEIGHTS * WEIGHT / 2) as u64,
        "the system did not get the memory back: {unload}"
    );
}

#[tokio::test(start_paused = true)]
async fn an_idle_model_is_unloaded_after_the_chosen_time_and_the_next_hold_keeps_its_first_words() {
    LocalSet::new()
        .run_until(async {
            let dir = std::env::temp_dir().join(format!("thalvi-idle-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let kinds = RecordKinds {
                metrics: true,
                ..RecordKinds::default()
            };
            let mut idle = Idle::start(Recorder::in_dir(kinds, &dir).unwrap());
            let mut unloaded = idle.link.unloaded_updates();
            idle.shows("listening never started", |shown| {
                matches!(shown, Status::Listening)
            })
            .await;

            tokio::time::sleep(NEARLY).await;
            assert!(idle.loaded(), "unloaded before its time");
            idle.key.set(true);
            idle.shows("the first hold did not start", |shown| {
                matches!(shown, Status::Capturing { .. })
            })
            .await;
            idle.say(1);
            idle.hears(&[1]).await;
            idle.release(1).await;

            tokio::time::sleep(NEARLY).await;
            assert!(
                idle.loaded(),
                "the capture did not start the idle time again"
            );
            assert!(
                !unloaded.has_changed().unwrap(),
                "there is nothing to tell yet"
            );
            assert_eq!(*unloaded.borrow(), None);
            tokio::time::sleep(Duration::from_secs(20)).await;
            assert!(!idle.loaded(), "still loaded after the idle time");
            assert!(unloaded.has_changed().unwrap(), "nobody is told");
            assert!(unloaded.borrow_and_update().is_some());
            idle.shows("an unload is no failure", |shown| {
                matches!(shown, Status::Done { .. })
            })
            .await;

            idle.heard.frames.lock().unwrap().clear();
            idle.key.set(true);
            idle.shows("the reload was not shown", |shown| {
                matches!(shown, Status::Starting { loading: true, .. })
            })
            .await;
            assert!(
                unloaded.has_changed().unwrap(),
                "nobody is told of the load"
            );
            assert_eq!(*unloaded.borrow_and_update(), None, "it loads again");
            for sample in [2, 3, 4] {
                idle.say(sample);
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
            assert!(
                idle.heard.frames.lock().unwrap().is_empty(),
                "the model is not loaded"
            );
            idle.loads.add_permits(1);
            idle.hears(&[2, 3, 4]).await;
            idle.release(2).await;

            idle.quit().await;
            let metrics = std::fs::read_to_string(dir.join("metrics.jsonl")).unwrap();
            std::fs::remove_dir_all(dir).unwrap();
            assert_unload_and_reload(&metrics);
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_check_in_settings_puts_the_idle_time_off_and_a_pause_or_a_locked_screen_does_not() {
    for locks in [false, true] {
        LocalSet::new()
            .run_until(async {
                let idle = Idle::start(Recorder::disabled());
                tokio::time::sleep(NEARLY).await;
                idle.link.send(Control::ModelsUsed);
                tokio::time::sleep(NEARLY).await;
                assert!(idle.loaded(), "the check did not put it off");
                if locks {
                    idle.link.screen_lock()(true);
                } else {
                    idle.link.send(Control::SetListening(false));
                }
                tokio::time::sleep(Duration::from_secs(20)).await;
                assert!(!idle.loaded(), "locks: {locks}: it counted as a use");
                idle.quit().await;
            })
            .await;
    }
}
