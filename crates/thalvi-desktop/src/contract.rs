//! Holds every recognizer session to the contract the engine relies on: one table of rows, each run against every session kind on a scripted backend.

mod echo;
mod helper;
mod live;
mod local;
mod openai;
mod realtime;

use std::any::Any;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use futures_util::FutureExt;
use tokio::sync::watch;

use crate::chosen::ChosenSession;
use crate::frame::{FRAME_SAMPLES, Frame};
use crate::recognizer::{FinalTranscript, RecognizerError, RecognizerEvent, RecognizerSession};
use crate::whisper::Launcher;

const WAIT: Duration = Duration::from_secs(5);
const SPEECH: Frame = [100; FRAME_SAMPLES];
const SILENCE: Frame = [0; FRAME_SAMPLES];
/// The silence a session that asks for it gets after a release.
const FLUSH: &str = "ZZZ";
/// How long a held answer waits for its release: longer than any check waits, so a check that
/// sees the backend let go has seen it before the hold ran out.
const GATE_LIMIT: Duration = Duration::from_secs(20);
/// More events than any scripted capture holds; a session that keeps answering past it is looping.
const MOST_EVENTS: usize = 100;
/// How often a check looks again before it takes an absent event for one that will not come.
const POLLS: usize = 50;
/// Enough audio for a GPU Whisper helper to start its first preview.
const PREVIEW_AUDIO: &str = "SSSSSSSSSSSSS";

type Check = Result<(), String>;

macro_rules! ensure {
    ($condition:expr, $($say:tt)+) => {
        if !$condition {
            return Err(format!($($say)+));
        }
    };
}

fn partial(text: &str) -> RecognizerEvent {
    RecognizerEvent::Partial(text.to_owned())
}

fn the_final(text: &str) -> RecognizerEvent {
    RecognizerEvent::Final(text.into())
}

/// What a scripted backend does with its answer.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Hold {
    No,
    /// A streaming model stays on its first frame until released; a buffered one holds its reply.
    Start,
    /// The backend keeps back the answer to the release (streaming) or to the request (buffered).
    Answer,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Says {
    Words,
    Fails,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scores {
    Absent,
    Valid,
    Mismatch,
    OutOfRange,
}

#[derive(Clone, Copy)]
struct Plan {
    says: Says,
    hold: Hold,
    /// A buffered backend that can show text before the end does so.
    preview: bool,
    /// What word confidence scores the realtime scripted backend sends with a final.
    scores: Scores,
}

impl Plan {
    const SAYS: Self = Self {
        says: Says::Words,
        hold: Hold::No,
        preview: false,
        scores: Scores::Absent,
    };
    const HELD: Self = Self {
        hold: Hold::Answer,
        ..Self::SAYS
    };
    const HELD_AT_START: Self = Self {
        hold: Hold::Start,
        ..Self::SAYS
    };
    const FAILS: Self = Self {
        says: Says::Fails,
        ..Self::SAYS
    };
    const PREVIEWS: Self = Self {
        preview: true,
        ..Self::HELD
    };
}

/// Holds a backend's answer until the test lets it go.
struct Gate {
    open: Mutex<bool>,
    changed: Condvar,
    now_open: watch::Sender<bool>,
}

impl Gate {
    fn new(open: bool) -> Self {
        Self {
            open: Mutex::new(open),
            changed: Condvar::new(),
            now_open: watch::channel(open).0,
        }
    }

    fn release(&self) {
        *self.open.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.changed.notify_all();
        self.now_open.send_replace(true);
    }

    /// For a backend on a thread of its own; gives up after [`GATE_LIMIT`] so a failed test ends.
    fn wait_blocking(&self) {
        let open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        drop(
            self.changed
                .wait_timeout_while(open, GATE_LIMIT, |open| !*open)
                .unwrap_or_else(PoisonError::into_inner),
        );
    }

    async fn wait(&self) {
        let _ = tokio::time::timeout(GATE_LIMIT, self.now_open.subscribe().wait_for(|open| *open))
            .await;
    }
}

/// What a scripted backend reports about itself, for the checks that look at the backend.
trait Probe: Send + Sync {
    /// The frames (streaming) or requests for the final text (buffered) the backend has been handed.
    fn received(&self) -> usize;

    /// What [`received`](Self::received) reaches when `sent` frames are on their way.
    fn settled(&self, sent: usize) -> usize;

    /// Whether the backend has what it will answer and waits to be released.
    fn holding(&self) -> bool;

    fn release(&self);

    /// Whether the backend has noticed that its session let go.
    fn let_go(&self) -> bool;
}

/// The counts the scripted backends share.
struct Counters {
    received: AtomicUsize,
    holding: AtomicBool,
    let_go: AtomicBool,
    gate: Gate,
    /// What `received` stays at when the backend stops at its first frame or request.
    settled: Option<usize>,
}

impl Counters {
    fn new(held: bool, settled: Option<usize>) -> Self {
        Self {
            received: AtomicUsize::new(0),
            holding: AtomicBool::new(false),
            let_go: AtomicBool::new(false),
            gate: Gate::new(!held),
            settled,
        }
    }
}

impl Probe for Arc<Counters> {
    fn received(&self) -> usize {
        self.received.load(Ordering::SeqCst)
    }

    fn settled(&self, sent: usize) -> usize {
        self.settled.unwrap_or(sent)
    }

    fn holding(&self) -> bool {
        self.holding.load(Ordering::SeqCst)
    }

    fn release(&self) {
        self.gate.release();
    }

    fn let_go(&self) -> bool {
        self.let_go.load(Ordering::SeqCst)
    }
}

/// A scripted speaker for the streaming backends: a loud frame adds the next word to the stretch
/// it is in, and the first quiet frame after a stretch ends it.
#[derive(Default)]
struct Voice {
    stretch: Vec<&'static str>,
    said: usize,
}

impl Voice {
    const WORDS: [&'static str; 3] = ["one", "two", "three"];

    fn hear(&mut self, loud: bool) -> Vec<RecognizerEvent> {
        if loud {
            self.stretch
                .push(Self::WORDS[self.said % Self::WORDS.len()]);
            self.said += 1;
            vec![RecognizerEvent::Partial(self.stretch.join(" "))]
        } else {
            self.end()
        }
    }

    fn end(&mut self) -> Vec<RecognizerEvent> {
        if self.stretch.is_empty() {
            return Vec::new();
        }
        let text = self.stretch.join(" ");
        self.stretch.clear();
        vec![RecognizerEvent::Final(text.into())]
    }
}

/// Ends a scripted server with its test.
struct EndsWithTest(tokio::task::JoinHandle<()>);

impl Drop for EndsWithTest {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A session on its scripted backend.
struct Opened<S> {
    session: S,
    probe: Box<dyn Probe>,
    /// What a buffered backend answers once the capture has ended.
    answer: Vec<RecognizerEvent>,
    /// The text a buffered backend shows before the end, when it can.
    preview: Option<&'static str>,
    /// Keeps the backend running.
    backend: Box<dyn Any>,
}

/// What a streaming session answers on the rows that read its words.
struct Words {
    /// To two stretches of speech, `SSZSZ`.
    two_stretches: Vec<RecognizerEvent>,
    /// To one stretch, `SSS`, before and after the end of its input, not counting [`RecognizerEvent::Ended`].
    one_stretch: Vec<RecognizerEvent>,
}

impl Words {
    /// What the scripted backends say: a word for every loud frame.
    fn per_frame() -> Self {
        Self {
            two_stretches: vec![
                partial("one"),
                partial("one two"),
                the_final("one two"),
                partial("three"),
                the_final("three"),
            ],
            one_stretch: vec![
                partial("one"),
                partial("one two"),
                partial("one two three"),
                the_final("one two three"),
            ],
        }
    }
}

/// One session kind: its scripted backend, and how to make it speak, fail and say what it received.
trait Adapter {
    type Session: RecognizerSession;
    type Launcher: Launcher;

    /// Whether the session holds its audio until the capture ends.
    const BUFFERED: bool;
    /// Whether a streaming session counts the audio it still owes and answers the end of its input.
    const TRACKS_BACKLOG: bool;

    fn name(&self) -> String;

    fn open(&self, plan: Plan) -> impl Future<Output = Opened<Self::Session>>;

    fn words(&self) -> Words {
        Words::per_frame()
    }

    /// The ISO 639-1 code of the language the scripted backend detects, which the session must
    /// report once it has answered; none for a backend that detects no language.
    fn detected_language() -> Option<&'static str> {
        None
    }

    /// Whether the scripted backend marks its final as cut short.
    fn detected_length_stop() -> bool {
        false
    }

    /// Whether its scripted backend sends word confidence scores with a realtime final.
    fn scripted_scores() -> bool {
        false
    }
}

/// An adapter whose session `ChosenSession` can wrap.
trait Wrap: Adapter {
    fn choose(session: Self::Session) -> ChosenSession<Self::Launcher>;
}

/// `ChosenSession` around the session of `A`, on the same backend.
struct Chosen<A>(A);

impl<A: Wrap> Adapter for Chosen<A> {
    type Session = ChosenSession<A::Launcher>;
    type Launcher = A::Launcher;

    const BUFFERED: bool = A::BUFFERED;
    const TRACKS_BACKLOG: bool = A::TRACKS_BACKLOG;

    fn name(&self) -> String {
        format!("ChosenSession around {}", self.0.name())
    }

    fn words(&self) -> Words {
        self.0.words()
    }

    fn scripted_scores() -> bool {
        A::scripted_scores()
    }

    async fn open(&self, plan: Plan) -> Opened<Self::Session> {
        let opened = self.0.open(plan).await;
        Opened {
            session: A::choose(opened.session),
            probe: opened.probe,
            answer: opened.answer,
            preview: opened.preview,
            backend: opened.backend,
        }
    }
}

/// How a check waits for the next event.
#[derive(Clone, Copy)]
enum Wait {
    Patient,
    /// Drops the wait after every turn of the runtime and asks again.
    Dropping,
}

async fn next<S: RecognizerSession>(
    session: &mut S,
    wait: Wait,
) -> Result<Result<RecognizerEvent, RecognizerError>, String> {
    let waiting = async {
        match wait {
            Wait::Patient => session.next_event().await,
            Wait::Dropping => loop {
                tokio::select! {
                    biased;
                    answer = session.next_event() => break answer,
                    () = tokio::task::yield_now() => {}
                }
            },
        }
    };
    tokio::time::timeout(WAIT, waiting)
        .await
        .map_err(|_| format!("no event came within {WAIT:?}"))
}

/// Reads events until `last` says the one just read is the last.
async fn take_until<S: RecognizerSession>(
    session: &mut S,
    wait: Wait,
    mut last: impl FnMut(&RecognizerEvent) -> bool,
) -> Result<Vec<RecognizerEvent>, String> {
    let mut events = Vec::new();
    loop {
        match next(session, wait).await? {
            Ok(event) => {
                let done = last(&event);
                events.push(event);
                if done {
                    return Ok(events);
                }
                ensure!(
                    events.len() <= MOST_EVENTS,
                    "more than {MOST_EVENTS} events came and none was the last: {events:?}"
                );
            }
            Err(error) => return Err(format!("next_event failed after {events:?}: {error}")),
        }
    }
}

async fn take<S: RecognizerSession>(
    session: &mut S,
    wait: Wait,
    count: usize,
) -> Result<Vec<RecognizerEvent>, String> {
    let mut left = count;
    take_until(session, wait, |_| {
        left -= 1;
        left == 0
    })
    .await
}

/// The first answer that comes without the test waiting for one.
async fn extra<S: RecognizerSession>(
    session: &mut S,
) -> Option<Result<RecognizerEvent, RecognizerError>> {
    for _ in 0..POLLS {
        tokio::task::yield_now().await;
        if let Some(answer) = session.next_event().now_or_never() {
            return Some(answer);
        }
    }
    None
}

/// Asks for the next event and drops the wait, `times` over.
async fn drop_waits<S: RecognizerSession>(session: &mut S, times: usize) {
    for _ in 0..times {
        drop(session.next_event().now_or_never());
        tokio::task::yield_now().await;
    }
}

/// Polls `ready` until it holds, within [`WAIT`].
async fn eventually(what: &str, ready: impl Fn() -> bool) -> Check {
    let polling = async {
        while !ready() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    tokio::time::timeout(WAIT, polling)
        .await
        .map_err(|_| format!("{what} did not happen within {WAIT:?}"))
}

/// `pattern` as frames: `S` is speech and `Z` silence.
async fn send<S: RecognizerSession>(session: &mut S, pattern: &str) -> Check {
    for letter in pattern.chars() {
        let frame = if letter == 'S' { SPEECH } else { SILENCE };
        session
            .send_frame(&frame)
            .await
            .map_err(|error| format!("send_frame failed: {error}"))?;
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CutShort {
    No,
    Yes,
}

/// What a session answers about itself.
#[derive(Debug, PartialEq, Eq)]
struct Answers {
    buffers_audio: bool,
    final_wait: Duration,
    release_limit: Duration,
    behind: bool,
    needs_release_silence: bool,
    language: Option<String>,
    length_stop: CutShort,
}

impl Answers {
    fn of<S: RecognizerSession>(session: &S) -> Self {
        Self {
            buffers_audio: session.buffers_audio(),
            final_wait: session.final_wait(),
            release_limit: session.release_limit(),
            behind: session.behind(),
            needs_release_silence: session.needs_release_silence(),
            language: session.language().map(|language| language.to_string()),
            length_stop: if session.length_stop() {
                CutShort::Yes
            } else {
                CutShort::No
            },
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Said {
    Words,
    Nothing,
}

/// One capture from open to its answer, with what the session said about itself on the way.
struct Dictation {
    events: Vec<RecognizerEvent>,
    /// What came when the test did not wait for it, after the answer.
    afterwards: Option<Result<RecognizerEvent, RecognizerError>>,
    answers: Vec<(&'static str, Answers)>,
}

/// A streaming capture released by the user, or a buffered one ended, with the backend holding its
/// answer for a while.
async fn dictate<A: Adapter>(adapter: &A, said: Said) -> Result<Dictation, String> {
    dictate_with(adapter, said, Plan::HELD).await
}

async fn dictate_with<A: Adapter>(
    adapter: &A,
    said: Said,
    plan: Plan,
) -> Result<Dictation, String> {
    let mut opened = adapter.open(plan).await;
    let session = &mut opened.session;
    let mut answers = vec![("opened", Answers::of(session))];
    let heard = if said == Said::Words { "SSS" } else { "" };
    send(session, heard).await?;
    answers.push(("with its audio sent", Answers::of(session)));
    let events = if A::BUFFERED {
        session
            .finish_audio()
            .await
            .map_err(|error| format!("finish_audio failed: {error}"))?;
        drop_waits(session, 1).await;
        eventually("the backend's request", || opened.probe.holding()).await?;
        answers.push(("while the answer is outstanding", Answers::of(session)));
        opened.probe.release();
        take_until(session, Wait::Patient, |event| {
            matches!(event, RecognizerEvent::Final(_))
        })
        .await?
    } else {
        session.hold_released();
        if session.needs_release_silence() {
            send(session, FLUSH).await?;
        }
        session.input_ended();
        if said == Said::Words || A::TRACKS_BACKLOG {
            eventually("the backend holding its answer", || opened.probe.holding()).await?;
        }
        answers.push(("while the answer is outstanding", Answers::of(session)));
        opened.probe.release();
        match (A::TRACKS_BACKLOG, said) {
            (true, _) => {
                take_until(session, Wait::Patient, |event| {
                    *event == RecognizerEvent::Ended
                })
                .await?
            }
            (false, Said::Words) => {
                take_until(session, Wait::Patient, |event| {
                    matches!(event, RecognizerEvent::Final(_))
                })
                .await?
            }
            (false, Said::Nothing) => Vec::new(),
        }
    };
    if said == Said::Words && !A::TRACKS_BACKLOG {
        ensure!(
            session.final_completes_input() == A::BUFFERED,
            "only a buffered answer covers the whole input when progress is unknown"
        );
    }
    answers.push(("after the answer", Answers::of(session)));
    let afterwards = extra(session).await;
    Ok(Dictation {
        events,
        afterwards,
        answers,
    })
}

/// What a session did when its backend failed.
struct Failed {
    events: Vec<RecognizerEvent>,
    /// None when the session answered Ended instead.
    error: Option<RecognizerError>,
    afterwards: Option<Result<RecognizerEvent, RecognizerError>>,
}

async fn fail<A: Adapter>(adapter: &A) -> Result<Failed, String> {
    let mut opened = adapter.open(Plan::FAILS).await;
    let session = &mut opened.session;
    let mut events = Vec::new();
    let waiting = async {
        for letter in "SSS".chars() {
            let frame = if letter == 'S' { SPEECH } else { SILENCE };
            if let Err(error) = session.send_frame(&frame).await {
                return Some(error);
            }
        }
        if A::BUFFERED
            && let Err(error) = session.finish_audio().await
        {
            return Some(error);
        }
        loop {
            match session.next_event().await {
                Ok(RecognizerEvent::Ended) => {
                    events.push(RecognizerEvent::Ended);
                    return None;
                }
                Ok(event) => events.push(event),
                Err(error) => return Some(error),
            }
            if events.len() > MOST_EVENTS {
                return None;
            }
        }
    };
    let error = tokio::time::timeout(WAIT, waiting)
        .await
        .map_err(|_| format!("neither send_frame nor next_event failed within {WAIT:?}"))?;
    let afterwards = extra(session).await;
    Ok(Failed {
        events,
        error,
        afterwards,
    })
}

/// Row 1 for a buffered session: the wait is dropped before the backend answers and again after it
/// has the request, and the backend must be asked once.
async fn buffered_drops<A: Adapter>(adapter: &A) -> Check {
    let mut opened = adapter.open(Plan::HELD).await;
    let session = &mut opened.session;
    send(session, "SSS").await?;
    session
        .finish_audio()
        .await
        .map_err(|error| format!("finish_audio failed: {error}"))?;
    drop_waits(session, 20).await;
    eventually("the backend's request", || opened.probe.received() >= 1).await?;
    drop_waits(session, 20).await;
    opened.probe.release();
    let events = take_until(session, Wait::Dropping, |event| {
        matches!(event, RecognizerEvent::Final(_))
    })
    .await?;
    ensure!(
        events == opened.answer,
        "the events were {events:?}, expected {:?}",
        opened.answer
    );
    let asked = opened.probe.received();
    ensure!(
        asked == 1,
        "the backend received {asked} requests for the final text, expected 1"
    );
    let after = extra(session).await;
    ensure!(
        !matches!(after, Some(Ok(_))),
        "an event came after the final: {after:?}"
    );
    Ok(())
}

/// Rows 1 and 5 for a streaming session: two stretches of speech come out once and in order.
async fn two_stretches<A: Adapter>(adapter: &A, wait: Wait) -> Check {
    let mut opened = adapter.open(Plan::SAYS).await;
    let session = &mut opened.session;
    send(session, "SSZSZ").await?;
    let expected = adapter.words().two_stretches;
    let events = take(session, wait, expected.len()).await?;
    ensure!(
        events == expected,
        "the events were {events:?}, expected {expected:?}"
    );
    let after = extra(session).await;
    ensure!(
        after.is_none(),
        "an event came after the last final: {after:?}"
    );
    Ok(())
}

async fn a_dropped_wait_loses_nothing<A: Adapter>(adapter: &A) -> Check {
    if A::BUFFERED {
        buffered_drops(adapter).await
    } else {
        two_stretches(adapter, Wait::Dropping).await
    }
}

async fn the_kind_is_fixed<A: Adapter>(adapter: &A) -> Check {
    let dictation = dictate(adapter, Said::Words).await?;
    for (when, answers) in &dictation.answers {
        ensure!(
            answers.buffers_audio == A::BUFFERED,
            "buffers_audio was {} {when}, and the session is {}",
            answers.buffers_audio,
            if A::BUFFERED { "buffered" } else { "streaming" }
        );
    }
    Ok(())
}

async fn a_failure_is_an_error<A: Adapter>(adapter: &A) -> Check {
    let failed = fail(adapter).await?;
    ensure!(
        failed.error.is_some(),
        "the session answered Ended instead of an error: {:?}",
        failed.events
    );
    ensure!(
        !matches!(failed.afterwards, Some(Ok(RecognizerEvent::Ended))),
        "the session answered Ended after it failed"
    );
    Ok(())
}

async fn a_cancel_lets_go<A: Adapter>(adapter: &A) -> Check {
    let mut opened = adapter
        .open(if A::BUFFERED {
            Plan::HELD
        } else {
            Plan::HELD_AT_START
        })
        .await;
    let session = &mut opened.session;
    send(session, "SSS").await?;
    if A::BUFFERED {
        session
            .finish_audio()
            .await
            .map_err(|error| format!("finish_audio failed: {error}"))?;
        drop_waits(session, 1).await;
    }
    let settled = opened.probe.settled(3);
    eventually("the backend's first frame or request", || {
        opened.probe.received() >= settled
    })
    .await?;
    let before = opened.probe.received();
    opened.session.cancel().await;
    if !A::BUFFERED {
        opened.probe.release();
    }
    eventually("the backend noticing the cancel", || opened.probe.let_go()).await?;
    let after = opened.probe.received();
    ensure!(
        after == before,
        "the backend received {} after the cancel",
        after.saturating_sub(before)
    );
    Ok(())
}

async fn words_keep_their_order<A: Adapter>(adapter: &A) -> Check {
    two_stretches(adapter, Wait::Patient).await
}

async fn the_session_reports_the_detected_language<A: Adapter>(adapter: &A) -> Check {
    let Some(expected) = A::detected_language() else {
        return Ok(());
    };
    let dictation = dictate(adapter, Said::Words).await?;
    let (_, answers) = dictation
        .answers
        .last()
        .expect("a dictation records its answers");
    ensure!(
        answers.language.as_deref() == Some(expected),
        "after the answer, language() was {:?}, expected {expected:?}",
        answers.language
    );
    Ok(())
}

async fn the_session_reports_when_its_final_was_cut_short<A: Adapter>(adapter: &A) -> Check {
    if !A::detected_length_stop() {
        return Ok(());
    }
    let dictation = dictate(adapter, Said::Words).await?;
    let (_, answers) = dictation
        .answers
        .last()
        .expect("a dictation records its answers");
    ensure!(
        answers.length_stop == CutShort::Yes,
        "after the answer, length_stop() was false, expected true"
    );
    Ok(())
}

fn final_text(events: &[RecognizerEvent]) -> Result<&FinalTranscript, String> {
    events
        .iter()
        .find_map(|event| match event {
            RecognizerEvent::Final(text) => Some(text),
            _ => None,
        })
        .ok_or_else(|| format!("no final came in {events:?}"))
}

fn scripted_final<A: Adapter>(adapter: &A) -> Result<String, String> {
    adapter
        .words()
        .one_stretch
        .into_iter()
        .rev()
        .find_map(|event| match event {
            RecognizerEvent::Final(text) => Some(text.text().to_owned()),
            _ => None,
        })
        .ok_or_else(|| format!("{} has no scripted final", adapter.name()))
}

async fn a_valid_word_score_list_is_carried_with_the_final<A: Adapter>(adapter: &A) -> Check {
    let planned = Plan {
        scores: Scores::Valid,
        ..Plan::HELD
    };
    let dictation = dictate_with(adapter, Said::Words, planned).await?;
    let text = final_text(&dictation.events)?;
    let expected = scripted_final(adapter)?;
    ensure!(
        text.text() == expected,
        "the final text was {:?}, expected {expected:?}",
        text.text()
    );
    if A::scripted_scores() {
        ensure!(
            text.scores() == Some(&[0.9, 0.8, 0.7][..]),
            "the final carried scores {:?}, expected one score per word",
            text.scores()
        );
    } else {
        ensure!(
            text.scores().is_none(),
            "the final carried scores {:?} from a session that has none",
            text.scores()
        );
    }
    Ok(())
}

async fn invalid_word_score_lists_are_dropped<A: Adapter>(adapter: &A) -> Check {
    if !A::scripted_scores() {
        return Ok(());
    }
    let expected = scripted_final(adapter)?;
    for (case, scores) in [
        ("no list", Scores::Absent),
        ("words that differ", Scores::Mismatch),
        ("a score outside 0 to 1", Scores::OutOfRange),
    ] {
        let planned = Plan {
            scores,
            ..Plan::HELD
        };
        let dictation = dictate_with(adapter, Said::Words, planned).await?;
        let text = final_text(&dictation.events)?;
        ensure!(
            text.text() == expected,
            "{case}: the final text was {:?}, expected {expected:?}",
            text.text()
        );
        ensure!(
            text.scores().is_none(),
            "{case}: the final carried scores {:?}",
            text.scores()
        );
    }
    Ok(())
}

async fn a_release_finishes_what_was_said<A: Adapter>(adapter: &A) -> Check {
    for (said, case, mut expected) in [
        (Said::Words, "words", adapter.words().one_stretch),
        (Said::Nothing, "silence", Vec::new()),
    ] {
        if A::TRACKS_BACKLOG {
            expected.push(RecognizerEvent::Ended);
        }
        let dictation = dictate(adapter, said).await?;
        ensure!(
            dictation.events == expected,
            "after a release over {case} the events were {:?}, expected {expected:?}",
            dictation.events
        );
        ensure!(
            dictation.afterwards.is_none(),
            "after a release over {case} an event came after the answer: {:?}",
            dictation.afterwards
        );
        for (when, answers) in &dictation.answers {
            let owed = A::TRACKS_BACKLOG && *when == "while the answer is outstanding";
            ensure!(
                answers.behind == owed,
                "after a release over {case}, behind() was {} {when}, expected {owed}",
                answers.behind
            );
        }
    }
    Ok(())
}

async fn nothing_is_final_before_the_end<A: Adapter>(adapter: &A) -> Check {
    let mut opened = adapter.open(Plan::PREVIEWS).await;
    let session = &mut opened.session;
    send(session, PREVIEW_AUDIO).await?;
    if let Some(preview) = opened.preview {
        let shown = take(session, Wait::Patient, 1).await?;
        ensure!(
            shown == [partial(preview)],
            "before the end the events were {shown:?}, expected only the preview {preview:?} as a Partial"
        );
    }
    let early = extra(session).await;
    ensure!(early.is_none(), "an event came before the end: {early:?}");
    let asked = opened.probe.received();
    ensure!(
        asked == 0,
        "the backend received {asked} requests for the final text before the end"
    );
    Ok(())
}

async fn one_answer_after_the_end<A: Adapter>(adapter: &A) -> Check {
    let dictation = dictate(adapter, Said::Words).await?;
    let finals = dictation
        .events
        .iter()
        .filter(|event| matches!(event, RecognizerEvent::Final(_)))
        .count();
    ensure!(
        finals == 1 && !dictation.events.contains(&RecognizerEvent::Ended),
        "the answer was {:?}, expected exactly one Final and no Ended",
        dictation.events
    );
    ensure!(
        !matches!(dictation.afterwards, Some(Ok(_))),
        "a second event came after the Final: {:?}",
        dictation.afterwards
    );
    let failed = fail(adapter).await?;
    ensure!(
        !failed
            .events
            .iter()
            .any(|event| matches!(event, RecognizerEvent::Final(_) | RecognizerEvent::Ended)),
        "a failed request still gave {:?} before its error {:?}",
        failed.events,
        failed.error
    );
    ensure!(
        !matches!(failed.afterwards, Some(Ok(_))),
        "a second event came after the error: {:?}",
        failed.afterwards
    );
    Ok(())
}

async fn chosen_answers_as_the_session_it_wraps<A: Wrap>(adapter: &Chosen<A>) -> Check {
    let wrapped = dictate(&adapter.0, Said::Words).await?;
    let chosen = dictate(adapter, Said::Words).await?;
    for ((when, bare), (_, answers)) in wrapped.answers.iter().zip(&chosen.answers) {
        ensure!(
            bare == answers,
            "{when}: the wrapped session answers {bare:?}, ChosenSession answers {answers:?}"
        );
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Applies {
    Every,
    Streaming,
    Buffered,
}

/// The failures of one adapter's rows.
struct Report {
    adapter: String,
    buffered: bool,
    failures: Vec<String>,
}

impl Report {
    async fn row(&mut self, applies: Applies, name: &str, check: impl Future<Output = Check>) {
        let applicable = match applies {
            Applies::Every => true,
            Applies::Streaming => !self.buffered,
            Applies::Buffered => self.buffered,
        };
        if !applicable {
            return;
        }
        if let Err(why) = check.await {
            self.failures
                .push(format!("contract: {name} [{}]\n  {why}", self.adapter));
        }
    }
}

async fn rows<A: Adapter>(adapter: &A) -> Report {
    let mut report = Report {
        adapter: adapter.name(),
        buffered: A::BUFFERED,
        failures: Vec::new(),
    };
    report
        .row(
            Applies::Every,
            "a dropped wait loses nothing",
            a_dropped_wait_loses_nothing(adapter),
        )
        .await;
    report
        .row(
            Applies::Every,
            "the kind is fixed",
            the_kind_is_fixed(adapter),
        )
        .await;
    report
        .row(
            Applies::Every,
            "a failure is an error",
            a_failure_is_an_error(adapter),
        )
        .await;
    report
        .row(
            Applies::Every,
            "a cancel lets go",
            a_cancel_lets_go(adapter),
        )
        .await;
    report
        .row(
            Applies::Every,
            "the session reports the detected language",
            the_session_reports_the_detected_language(adapter),
        )
        .await;
    report
        .row(
            Applies::Every,
            "the session reports a cut-short final",
            the_session_reports_when_its_final_was_cut_short(adapter),
        )
        .await;
    report
        .row(
            Applies::Every,
            "a valid word score list is carried with the final",
            a_valid_word_score_list_is_carried_with_the_final(adapter),
        )
        .await;
    report
        .row(
            Applies::Every,
            "invalid word score lists are dropped",
            invalid_word_score_lists_are_dropped(adapter),
        )
        .await;
    report
        .row(
            Applies::Streaming,
            "words keep their order",
            words_keep_their_order(adapter),
        )
        .await;
    report
        .row(
            Applies::Streaming,
            "a release finishes what was said",
            a_release_finishes_what_was_said(adapter),
        )
        .await;
    report
        .row(
            Applies::Buffered,
            "nothing is final before the end",
            nothing_is_final_before_the_end(adapter),
        )
        .await;
    report
        .row(
            Applies::Buffered,
            "one answer after the end",
            one_answer_after_the_end(adapter),
        )
        .await;
    report
}

async fn kind<A: Wrap>(adapter: A, failures: &mut Vec<String>) {
    failures.extend(rows(&adapter).await.failures);
    let chosen = Chosen(adapter);
    let mut report = rows(&chosen).await;
    report
        .row(
            Applies::Every,
            "ChosenSession answers as the session it wraps",
            chosen_answers_as_the_session_it_wraps(&chosen),
        )
        .await;
    failures.extend(report.failures);
}

#[tokio::test]
async fn every_session_keeps_the_contract_the_engine_relies_on() {
    let mut failures = Vec::new();
    Box::pin(kind(local::Local, &mut failures)).await;
    Box::pin(kind(realtime::Realtime, &mut failures)).await;
    Box::pin(kind(openai::OpenAi, &mut failures)).await;
    Box::pin(kind(helper::Whisper, &mut failures)).await;
    failures.extend(rows(&echo::Echo::<false, true>).await.failures);
    failures.extend(rows(&echo::Echo::<true, false>).await.failures);
    failures.extend(rows(&echo::Echo::<false, false>).await.failures);
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}
