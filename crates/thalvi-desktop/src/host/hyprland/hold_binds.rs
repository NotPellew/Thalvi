//! Binds the hold and write keys in Hyprland at runtime, and puts them back after a config reload.

mod events;

pub(super) use events::Events;
use events::follow;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::Deserialize;

use crate::hold::{Action, KeyBind, KeyName, ListKey};
use crate::host::command::{CommandRunner, tool};
use crate::host::{HoldReport, HoldSource, HoldWatch, HostError};

/// What the user is told when Hyprland's reloads can no longer be followed.
const RELOADS_NOT_FOLLOWED: &str = "Thalvi cannot follow Hyprland's config reloads. Thalvi's shortcuts stop working after a reload until Thalvi is restarted.";

/// The submap whose binds take the keys of the open list of recent dictations.
pub(super) const LIST: &str = "thalvi";

/// What the binds on Enter announce.
const ENTER: &str = "thalvi-enter";

/// A key as Hyprland knows it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Key {
    /// The XKB keycode: 8 above the evdev code, which for F1 to F12 is the scan code.
    code: i64,
    name: String,
}

impl From<&KeyName> for Key {
    fn from(key: &KeyName) -> Self {
        Self {
            code: i64::from(key.scan_code()) + 8,
            name: key.to_string(),
        }
    }
}

impl From<ListKey> for Key {
    fn from(key: ListKey) -> Self {
        let (code, name) = match key {
            ListKey::Up => (111, "Up"),
            ListKey::Down => (116, "Down"),
            ListKey::Enter => (36, "Return"),
            ListKey::Escape => (9, "Escape"),
        };
        Self {
            code,
            name: name.to_owned(),
        }
    }
}

/// Every way a bind can name `key`, in the order Thalvi prefers them. `unbind` removes all binds
/// with one spelling, so Thalvi takes one the user's binds do not use.
fn spellings(key: &Key) -> [String; 3] {
    let lower = key.name.to_ascii_lowercase();
    [format!("code:{}", key.code), key.name.clone(), lower]
}

/// One bind Thalvi asks of Hyprland: a key that runs `arg` in `dispatcher`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Bind {
    key: Key,
    /// Fires when the key goes up instead of down.
    release: bool,
    /// Leaves the key to the focused app and fires whichever modifiers are held; any other bind
    /// takes the key and fires only without one.
    passes: bool,
    /// The submap it works in; empty for the default one.
    submap: &'static str,
    dispatcher: &'static str,
    arg: String,
}

impl Bind {
    /// A bind of the default submap that runs `command`.
    fn exec(key: Key, release: bool, command: String) -> Self {
        Self {
            key,
            release,
            passes: false,
            submap: "",
            dispatcher: "exec",
            arg: command,
        }
    }

    /// The binds that report Enter, on the main keys and on the keypad.
    fn enters() -> [Self; 2] {
        [
            ListKey::Enter.into(),
            Key {
                code: 104,
                name: "KP_Enter".to_owned(),
            },
        ]
        .map(|key| Self {
            key,
            release: false,
            passes: true,
            submap: "",
            dispatcher: "event",
            arg: ENTER.to_owned(),
        })
    }

    /// The commands that add this bind with its key spelled as `name`.
    fn keywords(&self, name: &str) -> Vec<String> {
        let bind = match (self.release, self.passes) {
            (true, _) => "bindrti",
            (false, true) => "bindni",
            (false, false) => "bind",
        };
        let add = format!("keyword {bind} , {name}, {}, {}", self.dispatcher, self.arg);
        if self.submap.is_empty() {
            return vec![add];
        }
        vec![
            format!("keyword submap {}", self.submap),
            add,
            "keyword submap reset".to_owned(),
        ]
    }

    /// Whether `row` is this very bind.
    fn is(&self, row: &Row) -> bool {
        row.on(&self.key)
            && row.release == self.release
            && row.submap == self.submap
            && row.dispatcher == self.dispatcher
            && row.arg.trim() == self.arg
    }
}

/// One bind as `hyprctl -j binds` prints it.
#[derive(Deserialize)]
struct Row {
    #[serde(default)]
    release: bool,
    #[serde(default)]
    modmask: u32,
    /// Empty for the default submap.
    #[serde(default)]
    submap: String,
    /// Empty when the bind names its key by `keycode`.
    #[serde(default)]
    key: String,
    #[serde(default)]
    keycode: i64,
    #[serde(default)]
    dispatcher: String,
    #[serde(default)]
    arg: String,
}

impl Row {
    /// Whether the bind fires on `key` pressed alone, which is when a bind of Thalvi's would.
    fn on(&self, key: &Key) -> bool {
        self.modmask == 0 && (self.keycode == key.code || self.key.eq_ignore_ascii_case(&key.name))
    }

    /// The key as `unbind` must spell it to remove this bind.
    fn spelled(&self) -> String {
        if self.key.is_empty() {
            format!("code:{}", self.keycode)
        } else {
            self.key.clone()
        }
    }

    fn names_thalvi(&self) -> bool {
        self.arg.to_ascii_lowercase().contains("thalvi")
    }

    /// Whether the bind runs Thalvi's own program, whoever wrote it.
    fn runs_thalvi(&self) -> bool {
        self.dispatcher == "exec" && self.names_thalvi()
    }

    /// Whether the bind reports one of Thalvi's hold key rows, whoever wrote it.
    fn is_thalvi_hold(&self) -> bool {
        let words: Vec<&str> = self.arg.split_whitespace().collect();
        let legacy = words.last().is_some_and(|word| {
            ["hold-start", "hold-end", "write-start", "write-end"].contains(word)
        });
        let row = words.len() >= 3
            && words[words.len() - 3] == "key"
            && matches!(words[words.len() - 1], "down" | "up");
        let list = words.len() >= 2 && words[words.len() - 2] == "list-key";
        self.runs_thalvi() && (legacy || row || list)
    }

    /// Whether the bind reports Thalvi's Control key, whoever wrote it.
    fn is_thalvi_control(&self) -> bool {
        self.runs_thalvi() && self.arg.split_whitespace().next_back() == Some("control-toggle")
    }

    /// Whether this is a Thalvi bind whose program, the first shell word, is an absolute path that no longer exists.
    fn is_leftover(&self) -> bool {
        if !(self.is_thalvi_hold() || self.is_thalvi_control()) {
            return false;
        }
        let mut word = String::new();
        let mut quoted = false;
        let mut chars = self.arg.trim_start().chars();
        while let Some(c) = chars.next() {
            match c {
                '\'' => quoted = !quoted,
                '\\' if !quoted => match chars.next() {
                    Some(c) => word.push(c),
                    None => return false,
                },
                c if c.is_whitespace() && !quoted => break,
                c => word.push(c),
            }
        }
        !quoted && Path::new(&word).is_absolute() && !Path::new(&word).exists()
    }
}

/// `exe` as one shell word for the `exec` of a bind.
fn quoted(exe: &Path) -> Result<String, HostError> {
    // A `;` would end the command in `hyprctl --batch`.
    exe.to_str()
        .filter(|path| !path.chars().any(|c| c == ';' || c.is_control()))
        .map(|path| format!("'{}'", path.replace('\'', r"'\''")))
        .ok_or_else(|| {
            HostError::Unsupported(format!(
                "Thalvi's path {} cannot be used in a Hyprland bind, so the hold keys cannot be bound.",
                exe.display()
            ))
        })
}

/// Refuses a key with a modifier, and `AltGr`, which is one: Hyprland types a held modifier into the paste.
pub(super) fn check(keys: &[KeyBind]) -> Result<(), HostError> {
    keys.iter().try_for_each(|bind| key_alone(&bind.key))
}

/// Refuses one key Hyprland can take only alone, without a modifier.
///
/// # Errors
/// [`HostError::Unsupported`] naming the key.
fn key_alone(key: &KeyName) -> Result<(), HostError> {
    if key.modifiers().is_empty() && !key.is_altgr() {
        return Ok(());
    }
    Err(HostError::Unsupported(format!(
        "Hyprland can bind only F1 to F12 without a modifier for the keys, not {key}."
    )))
}

/// The binds each row needs: a Hold key and the paste-last key fire on their press and their
/// release, and every other row only on the press. A paste-last row adds the list's submap, where
/// Hyprland runs no other bind: its own release, which also leaves the submap in case Thalvi is
/// gone, and the keys that work the list. Enter is reported beside them all.
fn wanted(exe: &Path, keys: &[KeyBind]) -> Result<Vec<Bind>, HostError> {
    check(keys)?;
    let exe = quoted(exe)?;
    let mut binds = Vec::new();
    for (row, bind) in keys.iter().enumerate() {
        let key = Key::from(&bind.key);
        binds.push(Bind::exec(
            key.clone(),
            false,
            format!("{exe} key {row} down"),
        ));
        if !bind.acts_on_release() {
            continue;
        }
        let release = Bind::exec(key, true, format!("{exe} key {row} up"));
        binds.push(release.clone());
        if bind.action == Action::PasteLast {
            let listed = Bind {
                submap: LIST,
                dispatcher: "event",
                arg: format!("thalvi-release-{row}"),
                ..release
            };
            binds.push(listed.clone());
            binds.push(Bind {
                dispatcher: "submap",
                arg: "reset".to_owned(),
                ..listed
            });
        }
    }
    if keys.iter().any(|bind| bind.action == Action::PasteLast) {
        binds.extend(ListKey::ALL.map(|key| Bind {
            submap: LIST,
            dispatcher: "event",
            key: key.into(),
            release: false,
            passes: false,
            arg: format!("thalvi-list-{}", key.name()),
        }));
    }
    binds.extend(Bind::enters());
    Ok(binds)
}

/// Each key of `binds` once, in their order.
fn keys_of<'a>(binds: impl IntoIterator<Item = &'a Bind>) -> Vec<&'a Key> {
    let mut keys = Vec::new();
    for bind in binds {
        if !keys.contains(&&bind.key) {
            keys.push(&bind.key);
        }
    }
    keys
}

/// What Hyprland needs to hold every wanted bind.
#[derive(Default)]
struct Changes<'a> {
    /// Spellings that only obsolete binds of Thalvi or leftovers from a missing executable use.
    unbind: Vec<String>,
    /// Each bind to add, with the spelling of its key.
    add: Vec<(String, &'a Bind)>,
}

/// The binds of `wanted` that Hyprland lacks, or the notice why they cannot be added: a hold bind
/// that Thalvi did not add holds a key, or the user's binds leave no spelling of it. Any other bind
/// of the user's shares the key. A bind identical to a wanted one is adopted, so it is neither added
/// again nor in the way, and a leftover is replaced.
fn missing<'a>(wanted: &[&'a Bind], rows: &[Row], owned: &[&Bind]) -> Result<Changes<'a>, String> {
    let keys = keys_of(wanted.iter().copied());
    let (mut doubled, mut control_doubled, mut taken) = (Vec::new(), Vec::new(), Vec::new());
    let mut changes = Changes::default();
    for key in keys {
        let (stale, others): (Vec<_>, Vec<_>) =
            rows.iter().filter(|row| row.on(key)).partition(|row| {
                row.is_leftover()
                    || (owned.iter().any(|bind| bind.is(row))
                        && !wanted.iter().any(|bind| bind.is(row)))
            });
        let foreign: Vec<_> = others
            .into_iter()
            .filter(|row| !wanted.iter().any(|bind| bind.is(row)))
            .collect();
        // A bind of another submap never fires beside a wanted one, and one that passes its key on
        // takes nothing from another Thalvi.
        let beside = |row: &&&Row| {
            let mut on_key = wanted.iter().filter(|bind| bind.key == *key);
            on_key.any(|bind| !bind.passes && bind.submap == row.submap)
        };
        if foreign
            .iter()
            .filter(beside)
            .any(|row| row.is_thalvi_hold())
        {
            doubled.push(key.name.clone());
            continue;
        }
        if foreign
            .iter()
            .filter(beside)
            .any(|row| row.is_thalvi_control())
        {
            control_doubled.push(key.name.clone());
            continue;
        }
        let foreign_uses = |name: &str| foreign.iter().any(|row| row.spelled() == name);
        let (stuck, removable): (Vec<_>, Vec<_>) = stale
            .into_iter()
            .partition(|row| foreign_uses(&row.spelled()));
        let mut unbind: Vec<String> = Vec::new();
        for row in removable {
            if !unbind.contains(&row.spelled()) {
                unbind.push(row.spelled());
            }
        }
        let add: Vec<&Bind> = wanted
            .iter()
            .copied()
            .filter(|bind| {
                bind.key == *key
                    && !rows
                        .iter()
                        .any(|row| bind.is(row) && !unbind.contains(&row.spelled()))
            })
            .collect();
        let free = spellings(key).into_iter().find(|name| !foreign_uses(name));
        // A stuck leftover runs nothing, but an obsolete bind of this Thalvi would start a second action.
        if foreign.iter().filter(beside).any(|row| row.names_thalvi())
            || stuck.iter().any(|row| !row.is_leftover())
            || (free.is_none() && !add.is_empty())
        {
            taken.push(key.name.clone());
            continue;
        }
        changes.unbind.extend(unbind);
        if let Some(name) = free {
            changes
                .add
                .extend(add.into_iter().map(|bind| (name.clone(), bind)));
        }
    }
    let mut notices = Vec::new();
    if !doubled.is_empty() {
        notices.push(format!(
            "Hyprland already binds {} to Thalvi with binds this Thalvi did not add, so one press would start two holds. Remove the hold-start, hold-end, write-start, write-end and key lines from hyprland.conf, or quit the other Thalvi that holds them.",
            doubled.join(" and ")
        ));
    }
    if !control_doubled.is_empty() {
        notices.push(format!(
            "Hyprland already binds {} to Thalvi with binds this Thalvi did not add, so one press would reach the running Thalvi twice. Remove the control-toggle lines from hyprland.conf, or quit the other Thalvi that holds them.",
            control_doubled.join(" and ")
        ));
    }
    match &taken[..] {
        [] => {}
        [key] => notices.push(format!(
            "{key} is already bound in Hyprland. Pick another key or remove that bind."
        )),
        _ => notices.push(format!(
            "{} are already bound in Hyprland. Pick other keys or remove those binds.",
            taken.join(" and ")
        )),
    }
    if !notices.is_empty() {
        return Err(notices.join(" "));
    }
    Ok(changes)
}

/// Successful watches, in installation order. The newest watch for a key owns that key while
/// the settings save is in flight. If the save fails its drop restores the older watch.
#[derive(Clone, Default)]
pub(super) struct Installed(Arc<Mutex<Vec<Arc<[Bind]>>>>);

impl Installed {
    fn watches(&self) -> MutexGuard<'_, Vec<Arc<[Bind]>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn latest<'a>(watches: &'a [Arc<[Bind]>], key: &Key) -> impl Iterator<Item = &'a Bind> {
    watches
        .iter()
        .rev()
        .find(|binds| binds.iter().any(|bind| bind.key == *key))
        .into_iter()
        .flat_map(move |binds| binds.iter().filter(move |bind| bind.key == *key))
}

fn owned(watches: &[Arc<[Bind]>]) -> Vec<&Bind> {
    watches.iter().flat_map(|binds| binds.iter()).collect()
}

/// Whether a watch relies on its binds in [`Installed`]: only a bound watch gives them up when dropped.
enum State {
    /// The first bind was refused; a reload may still bind them.
    Waiting,
    Bound,
    Gone,
}

struct Shared<R> {
    run: Arc<R>,
    installed: Installed,
    binds: Arc<[Bind]>,
    state: Mutex<State>,
    tell: Box<dyn Fn(HoldReport) + Send + Sync>,
    /// What the binds report, for messages: "hold keys" or "Control key".
    what: &'static str,
}

impl<R: CommandRunner> Shared<R> {
    fn rows(&self) -> Result<Vec<Row>, HostError> {
        let list = self
            .run
            .run("hyprctl", &["-j", "binds"], None)
            .map_err(|error| tool(&error))?;
        serde_json::from_str(&list).map_err(|_| {
            HostError::NothingTyped("The desktop returned an invalid bind list.".to_owned())
        })
    }

    /// Adds the binds Hyprland lacks, after checking that nothing else holds their keys.
    fn ensure(&self, wanted: &[&Bind], owned: &[&Bind]) -> Result<(), HostError> {
        let rows = self.rows()?;
        let Changes { unbind, add } =
            missing(wanted, &rows, owned).map_err(HostError::Unsupported)?;
        if unbind.is_empty() && add.is_empty() {
            return Ok(());
        }
        let mut commands: Vec<String> = unbind
            .iter()
            .map(|name| format!("keyword unbind , {name}"))
            .collect();
        commands.extend(add.iter().flat_map(|(name, bind)| bind.keywords(name)));
        let batch = commands.join("; ");
        let refusal = match self.run.run("hyprctl", &["--batch", &batch], None) {
            Ok(reply) => {
                let replies: Vec<&str> = reply
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .collect();
                if replies.len() == commands.len() && replies.iter().all(|reply| *reply == "ok") {
                    return Ok(());
                }
                replies
                    .iter()
                    .find(|reply| **reply != "ok")
                    .map_or_else(|| "no answer".to_owned(), |reply| (*reply).to_owned())
            }
            Err(error) => error.to_string(),
        };
        // Some commands may have succeeded. Put back the owned bindings the batch replaced.
        let mut changed = unbind.clone();
        for (name, bind) in &add {
            let replaced = spellings(&bind.key)
                .iter()
                .any(|name| unbind.contains(name));
            if !changed.contains(name) && (replaced || !owned.iter().any(|old| old.key == bind.key))
            {
                changed.push(name.clone());
            }
        }
        self.unbind(&changed);
        let mut restore = Vec::new();
        for row in &rows {
            let name = row.spelled();
            if changed.contains(&name)
                && let Some(bind) = owned.iter().find(|bind| bind.is(row))
            {
                restore.extend(bind.keywords(&name));
            }
        }
        if !restore.is_empty()
            && let Err(error) = self
                .run
                .run("hyprctl", &["--batch", &restore.join("; ")], None)
        {
            (self.tell)(HoldReport::Problem(format!(
                "Thalvi could not restore its previous keys: {error}."
            )));
        }
        Err(HostError::NothingTyped(format!(
            "Hyprland would not bind the {}: {}.",
            self.what,
            refusal.trim_end_matches('.')
        )))
    }

    fn unbind(&self, keys: &[String]) {
        if keys.is_empty() {
            return;
        }
        let batch = keys
            .iter()
            .map(|key| format!("keyword unbind , {key}"))
            .collect::<Vec<_>>()
            .join("; ");
        if let Err(error) = self.run.run("hyprctl", &["--batch", &batch], None) {
            self.tell_kept(&error);
        }
    }

    fn tell_kept(&self, reason: &dyn std::fmt::Display) {
        (self.tell)(HoldReport::Problem(format!(
            "Thalvi could not remove its hold key binds from Hyprland: {reason} They stay until Hyprland reloads its config."
        )));
    }

    fn install(&self) -> Result<(), HostError> {
        let mut watches = self.installed.watches();
        self.ensure(&self.binds.iter().collect::<Vec<_>>(), &owned(&watches))?;
        watches.push(Arc::clone(&self.binds));
        Ok(())
    }

    fn uninstall(&self) {
        let mut watches = self.installed.watches();
        watches.retain(|binds| !Arc::ptr_eq(binds, &self.binds));
        let keys = keys_of(self.binds.iter());
        let free: Vec<_> = keys
            .iter()
            .copied()
            .filter(|key| latest(&watches, key).next().is_none())
            .collect();
        let restore: Vec<_> = keys.iter().flat_map(|key| latest(&watches, key)).collect();
        let mut owned = owned(&watches);
        owned.extend(self.binds.iter());
        if !restore.is_empty()
            && let Err(error) = self.ensure(&restore, &owned)
        {
            (self.tell)(HoldReport::Problem(format!(
                "Thalvi could not restore its previous keys: {error}."
            )));
        }
        self.unbind_own(&free, &owned);
    }

    /// Removes the `owned` binds on `keys`. One that shares its spelling with a bind of the user's
    /// stays, since `unbind` would take both, and the user is told.
    fn unbind_own(&self, keys: &[&Key], owned: &[&Bind]) {
        if keys.is_empty() {
            return;
        }
        let rows = match self.rows() {
            Ok(rows) => rows,
            Err(error) => {
                self.tell_kept(&error);
                return;
            }
        };
        let (own, others): (Vec<&Row>, Vec<&Row>) = rows
            .iter()
            .filter(|row| keys.iter().any(|key| row.on(key)))
            .partition(|row| owned.iter().any(|bind| bind.is(row)));
        let mut names: Vec<String> = own.iter().map(|row| row.spelled()).collect();
        names.sort_unstable();
        names.dedup();
        let (shared, free): (Vec<String>, Vec<String>) = names
            .into_iter()
            .partition(|name| others.iter().any(|row| row.spelled() == *name));
        self.unbind(&free);
        if !shared.is_empty() {
            self.tell_kept(&format!("another bind also uses {}.", shared.join(" and ")));
        }
    }

    /// Puts the binds back after Hyprland dropped them, unless something else took a key meanwhile.
    fn rebind(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(*state, State::Gone) {
            return;
        }
        let result = if matches!(*state, State::Waiting) {
            self.install()
        } else {
            let watches = self.installed.watches();
            let keys = keys_of(self.binds.iter());
            let wanted: Vec<_> = keys.iter().flat_map(|key| latest(&watches, key)).collect();
            self.ensure(&wanted, &owned(&watches))
        };
        match result {
            Ok(()) => {
                *state = State::Bound;
                (self.tell)(HoldReport::Working);
            }
            Err(error) => (self.tell)(HoldReport::Problem(format!(
                "{error} The {} will not work until that is fixed and Hyprland reloads its config again.",
                self.what
            ))),
        }
    }

    fn is_live(&self) -> bool {
        !matches!(
            *self.state.lock().unwrap_or_else(PoisonError::into_inner),
            State::Gone
        )
    }
}

/// Removes the binds when dropped.
struct HoldBinds<R: CommandRunner> {
    shared: Arc<Shared<R>>,
    close_events: Option<Box<dyn FnOnce() + Send>>,
}

impl<R: CommandRunner> Drop for HoldBinds<R> {
    fn drop(&mut self) {
        {
            let mut state = self
                .shared
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let bound = matches!(*state, State::Bound);
            *state = State::Gone;
            if bound {
                self.shared.uninstall();
            }
        }
        if let Some(close) = self.close_events.take() {
            close();
        }
    }
}

/// Binds the keys in Hyprland with `exe`'s `key` command and picker events, and keeps
/// them bound through config reloads announced on `events`. Dropping the watch removes them.
///
/// Problems that come later, with no call to return them from, go to `tell`.
///
/// # Errors
/// A key Hyprland cannot take, or an unusable program path. A bind in the way returns a waiting watch.
pub(super) fn bind<R: CommandRunner + 'static>(
    run: Arc<R>,
    installed: Installed,
    exe: &Path,
    keys: &[KeyBind],
    events: io::Result<Events>,
    tell: impl Fn(HoldReport) + Send + Sync + 'static,
) -> Result<HoldSource, HostError> {
    let mut binds = wanted(exe, keys)?;
    if !events.as_ref().is_ok_and(|events| events.picker.is_some()) {
        binds.retain(|bind| bind.dispatcher == "exec");
    }
    Ok(watch(
        run,
        installed,
        binds.into(),
        events,
        tell,
        "hold keys",
    ))
}

/// Binds the Control key in Hyprland to `exe`'s `control-toggle` command on its press alone, and
/// keeps it bound through config reloads announced on `events`. Dropping the watch removes it.
///
/// Problems that come later, with no call to return them from, go to `tell`.
///
/// # Errors
/// A key Hyprland cannot take, or an unusable program path. A bind in the way returns a waiting watch.
pub(super) fn bind_control<R: CommandRunner + 'static>(
    run: Arc<R>,
    installed: Installed,
    exe: &Path,
    key: &KeyName,
    events: io::Result<Events>,
    tell: impl Fn(HoldReport) + Send + Sync + 'static,
) -> Result<HoldSource, HostError> {
    key_alone(key)?;
    let command = format!("{} control-toggle", quoted(exe)?);
    let bind = Bind::exec(key.into(), false, command);
    Ok(watch(
        run,
        installed,
        vec![bind].into(),
        events,
        tell,
        "Control key",
    ))
}

/// Keeps `binds` in Hyprland and puts them back after a config reload announced on `events`;
/// dropping the watch removes them. A bind in the way refuses with a waiting watch that binds at
/// the next reload that allows it.
fn watch<R: CommandRunner + 'static>(
    run: Arc<R>,
    installed: Installed,
    binds: Arc<[Bind]>,
    events: io::Result<Events>,
    tell: impl Fn(HoldReport) + Send + Sync + 'static,
    what: &'static str,
) -> HoldSource {
    let shared = Arc::new(Shared {
        run,
        installed,
        binds,
        state: Mutex::new(State::Waiting),
        tell: Box::new(tell),
        what,
    });
    let refusal = match shared.install() {
        Ok(()) => {
            *shared.state.lock().unwrap_or_else(PoisonError::into_inner) = State::Bound;
            None
        }
        Err(error) => Some(error),
    };
    let close_events = if let Ok(Events {
        reader,
        close,
        picker,
    }) = events
    {
        let shared = Arc::clone(&shared);
        std::thread::spawn(move || {
            follow(
                reader,
                || shared.rebind(),
                |event| {
                    if let Some(picker) = &picker {
                        shared.picker_event(picker, event);
                    }
                },
            );
            if shared.is_live() {
                (shared.tell)(HoldReport::Problem(RELOADS_NOT_FOLLOWED.to_owned()));
            }
        });
        Some(close)
    } else {
        (shared.tell)(HoldReport::Problem(RELOADS_NOT_FOLLOWED.to_owned()));
        None
    };
    let watch = HoldWatch::new(HoldBinds {
        shared,
        close_events,
    });
    match refusal {
        Some(reason) => HoldSource::Refused { reason, watch },
        None => HoldSource::Watching(watch),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::mpsc;
    use std::time::Duration;

    use serde_json::json;

    use super::*;
    use crate::hold::{Action, KeyMode, KeyName};
    use crate::host::command::CommandError;
    use crate::host::command::fakes::FakeRunner;

    /// How long a test waits for something that must happen.
    const WAIT: Duration = Duration::from_secs(30);

    /// The binds of a Hyprland that obeys `keyword bind`, `bindrti`, `unbind` and `submap` through
    /// `hyprctl --batch` and lists them as `hyprctl -j binds` does.
    struct Compositor {
        binds: Mutex<Vec<serde_json::Value>>,
        /// The key whose binds Hyprland refuses.
        refuses: Mutex<Option<&'static str>>,
        /// Replies that stand in for Hyprland's own to a command containing the text.
        overrides: Mutex<Vec<(&'static str, Result<String, CommandError>)>>,
        runner: Arc<FakeRunner>,
    }

    impl Compositor {
        fn new(existing: Vec<serde_json::Value>) -> Arc<Self> {
            Arc::new_cyclic(|this: &std::sync::Weak<Self>| {
                let this = this.clone();
                Self {
                    binds: Mutex::new(existing),
                    refuses: Mutex::new(None),
                    overrides: Mutex::new(Vec::new()),
                    runner: Arc::new(FakeRunner::new(move |argv, _| {
                        this.upgrade()
                            .map_or_else(|| Ok(String::new()), |hypr| hypr.reply(argv))
                    })),
                }
            })
        }

        fn reply(&self, argv: &[String]) -> Result<String, CommandError> {
            let command = argv.join(" ");
            let overridden = self
                .overrides
                .lock()
                .unwrap()
                .iter()
                .find(|(text, _)| command.contains(text))
                .map(|(_, reply)| reply.clone());
            overridden.unwrap_or_else(|| Ok(self.answer(argv)))
        }

        fn answer(&self, argv: &[String]) -> String {
            let mut binds = self.binds.lock().unwrap();
            match argv {
                [_, json, query] if json == "-j" && query == "binds" => {
                    serde_json::Value::Array(binds.clone()).to_string()
                }
                [_, batch, commands] if batch == "--batch" => {
                    let mut replies = String::new();
                    let mut submap = "";
                    for command in commands.split("; ") {
                        let command = command.strip_prefix("keyword ").unwrap();
                        let (name, arguments) = command.split_once(' ').unwrap();
                        if name == "submap" {
                            submap = if arguments == "reset" { "" } else { arguments };
                            replies.push_str("ok\n");
                            continue;
                        }
                        let mut fields = arguments.splitn(4, ',').map(str::trim);
                        let (_mods, key) = (fields.next().unwrap(), fields.next().unwrap());
                        let refused = *self.refuses.lock().unwrap() == Some(key);
                        match name {
                            "unbind" => binds.retain(|bind| spelling(bind) != key),
                            _ if refused => {
                                replies.push_str("invalid dispatcher\n");
                                continue;
                            }
                            _ => {
                                let (dispatcher, arg) =
                                    (fields.next().unwrap(), fields.next().unwrap());
                                let bind = row(key, name == "bindrti", dispatcher, arg);
                                binds.push(within(submap, bind));
                            }
                        }
                        replies.push_str("ok\n");
                    }
                    replies
                }
                _ => String::new(),
            }
        }

        /// What Hyprland binds, as (key as it was spelled, release, command).
        fn bound(&self) -> Vec<(String, bool, String)> {
            self.binds
                .lock()
                .unwrap()
                .iter()
                .map(|bind| {
                    (
                        spelling(bind),
                        bind["release"].as_bool().unwrap(),
                        bind["arg"].as_str().unwrap().to_owned(),
                    )
                })
                .collect()
        }

        fn commands(&self) -> Vec<String> {
            self.runner.commands()
        }
    }

    /// A bind of `key`, which Hyprland lists by name or, for `code:75`, by keycode alone.
    fn row(key: &str, release: bool, dispatcher: &str, arg: &str) -> serde_json::Value {
        let (key, keycode) = match key.strip_prefix("code:") {
            Some(code) => ("", code.parse().unwrap()),
            None => (key, 0),
        };
        json!({"key": key, "keycode": keycode, "release": release, "modmask": 0, "dispatcher": dispatcher, "arg": arg})
    }

    /// `bind` in `submap`, which Hyprland lists as an empty name for the default one.
    fn within(submap: &str, mut bind: serde_json::Value) -> serde_json::Value {
        bind["submap"] = json!(submap);
        bind
    }

    fn spelling(bind: &serde_json::Value) -> String {
        match bind["key"].as_str().unwrap() {
            "" => format!("code:{}", bind["keycode"]),
            key => key.to_owned(),
        }
    }

    fn stranger(key: &str, modmask: u32, arg: &str) -> serde_json::Value {
        let mut bind = row(key, false, "exec", arg);
        bind["modmask"] = json!(modmask);
        bind
    }

    const EXE: &str = "/proc/self/exe";

    fn hold(name: &str) -> KeyBind {
        KeyBind::new(
            Action::Dictate,
            KeyMode::Hold,
            KeyName::parse(name).unwrap(),
        )
    }

    fn write(name: &str) -> KeyBind {
        KeyBind::new(Action::Write, KeyMode::Hold, KeyName::parse(name).unwrap())
    }

    /// Binds `keys` in `hypr` with no event stream, collecting what the user is told.
    fn bind_keys(
        hypr: &Compositor,
        installed: &Installed,
        exe: &str,
        keys: &[KeyBind],
    ) -> (Result<HoldWatch, HostError>, mpsc::Receiver<String>) {
        let (told, notices) = mpsc::channel();
        let watch = bind(
            Arc::clone(&hypr.runner),
            installed.clone(),
            Path::new(exe),
            keys,
            Err(io::ErrorKind::NotFound.into()),
            move |notice| {
                if let HoldReport::Problem(notice) = notice {
                    let _ = told.send(notice);
                }
            },
        )
        .and_then(watching);
        (watch, notices)
    }

    fn watching(source: HoldSource) -> Result<HoldWatch, HostError> {
        match source {
            HoldSource::Watching(watch) => Ok(watch),
            HoldSource::Refused { reason, .. } => Err(reason),
            HoldSource::Unavailable(reason) => panic!("Hyprland has hold keys: {reason}"),
        }
    }

    fn defaults() -> [KeyBind; 2] {
        [hold("F9"), write("F10")]
    }

    fn bound_by_thalvi(exe: &str, keys: &[KeyBind]) -> Vec<(String, bool, String)> {
        keys.iter()
            .enumerate()
            .flat_map(|(row, bind)| {
                let [key, ..] = spellings(&Key::from(&bind.key));
                let mut binds = vec![(key.clone(), false, format!("'{exe}' key {row} down"))];
                if bind.mode == KeyMode::Hold {
                    binds.push((key, true, format!("'{exe}' key {row} up")));
                }
                binds
            })
            .collect()
    }

    #[test]
    fn the_keys_are_bound_in_one_batch_that_quotes_the_path_for_the_shell() {
        for (exe, quoted) in [
            ("/opt/Thalvi/thalvi-desktop", "'/opt/Thalvi/thalvi-desktop'"),
            (
                "/home/me/Apps/Thalvi 1.0.AppImage",
                "'/home/me/Apps/Thalvi 1.0.AppImage'",
            ),
            (
                "/home/o'brien/$HOME/thalvi",
                r"'/home/o'\''brien/$HOME/thalvi'",
            ),
        ] {
            let hypr = Compositor::new(Vec::new());
            let (watch, _) = bind_keys(&hypr, &Installed::default(), exe, &defaults());
            assert!(watch.is_ok(), "{exe}");
            assert_eq!(
                hypr.commands(),
                [
                    "hyprctl -j binds".to_owned(),
                    format!(
                        "hyprctl --batch \
                         keyword bind , code:75, exec, {quoted} key 0 down; \
                         keyword bindrti , code:75, exec, {quoted} key 0 up; \
                         keyword bind , code:76, exec, {quoted} key 1 down; \
                         keyword bindrti , code:76, exec, {quoted} key 1 up"
                    )
                ],
                "{exe}"
            );
            assert_eq!(
                hypr.bound(),
                bound_by_thalvi(exe, &defaults())
                    .into_iter()
                    .map(|(key, release, arg)| (
                        key,
                        release,
                        arg.replace(&format!("'{exe}'"), quoted)
                    ))
                    .collect::<Vec<_>>(),
                "{exe}"
            );
        }
    }

    #[test]
    fn a_hold_row_binds_its_release_and_every_other_mode_only_its_press() {
        for (mode, release) in [
            (KeyMode::Hold, true),
            (KeyMode::Toggle, false),
            (KeyMode::Start, false),
            (KeyMode::Stop, false),
        ] {
            let row = KeyBind::new(Action::Dictate, mode, KeyName::f9());
            let hypr = Compositor::new(Vec::new());
            let (watch, _) = bind_keys(&hypr, &Installed::default(), EXE, &[row]);
            assert!(watch.is_ok(), "{mode:?}");
            assert_eq!(
                hypr.commands(),
                [
                    "hyprctl -j binds".to_owned(),
                    if release {
                        format!(
                            "hyprctl --batch keyword bind , code:75, exec, '{EXE}' key 0 down; keyword bindrti , code:75, exec, '{EXE}' key 0 up"
                        )
                    } else {
                        format!("hyprctl --batch keyword bind , code:75, exec, '{EXE}' key 0 down")
                    },
                ],
                "{mode:?}"
            );
            assert_eq!(
                hypr.bound(),
                if release {
                    vec![
                        ("code:75".to_owned(), false, format!("'{EXE}' key 0 down")),
                        ("code:75".to_owned(), true, format!("'{EXE}' key 0 up")),
                    ]
                } else {
                    vec![("code:75".to_owned(), false, format!("'{EXE}' key 0 down"))]
                },
                "{mode:?}"
            );
        }
    }

    #[test]
    fn a_paste_last_row_adds_the_list_keys_in_a_submap_of_their_own() {
        let paste = KeyBind::new(
            Action::PasteLast,
            KeyMode::Start,
            KeyName::parse("F8").unwrap(),
        );
        // Another submap of the user's leaves with Escape, spelled as Thalvi would.
        let users = vec![within("resize", row("code:9", false, "submap", "reset"))];
        let hypr = Compositor::new(users.clone());
        let (mut events, ours) = UnixStream::pair().unwrap();
        let (told, reports) = mpsc::channel();
        let (sent, received) = mpsc::channel();
        let changes = sent.clone();
        let (entered, enters) = mpsc::channel();
        let source = bind(
            Arc::clone(&hypr.runner),
            Installed::default(),
            Path::new(EXE),
            &[paste],
            Events::on(ours).map(|events| {
                events.with_picker(
                    move |row, change| changes.send(Err((row, change))).unwrap(),
                    move |key| sent.send(Ok(key)).unwrap(),
                    move || entered.send(()).unwrap(),
                )
            }),
            move |report| told.send(report).unwrap(),
        );
        let watch = source.and_then(watching).unwrap();
        let bound = || {
            let binds = hypr.binds.lock().unwrap();
            let field = |bind: &serde_json::Value, name| bind[name].as_str().unwrap().to_owned();
            let mut rows: Vec<_> = binds
                .iter()
                .map(|bind| {
                    let up = bind["release"] == true;
                    let does = format!("{} {}", field(bind, "dispatcher"), field(bind, "arg"));
                    (field(bind, "submap"), spelling(bind), up, does)
                })
                .collect();
            rows.sort();
            rows
        };
        let row = |submap: &str, key: &str, up, does: &str| {
            let does = does.replace("thalvi key", &format!("exec '{EXE}' key"));
            (submap.to_owned(), key.to_owned(), up, does)
        };
        let expected = [
            row("", "code:104", false, "event thalvi-enter"),
            row("", "code:36", false, "event thalvi-enter"),
            row("", "code:74", false, "thalvi key 0 down"),
            row("", "code:74", true, "thalvi key 0 up"),
            row("resize", "code:9", false, "submap reset"),
            row("thalvi", "Escape", false, "event thalvi-list-escape"),
            row("thalvi", "code:111", false, "event thalvi-list-up"),
            row("thalvi", "code:116", false, "event thalvi-list-down"),
            row("thalvi", "code:36", false, "event thalvi-list-enter"),
            row("thalvi", "code:74", true, "event thalvi-release-0"),
            row("thalvi", "code:74", true, "submap reset"),
        ];
        assert_eq!(bound(), expected);
        assert!(
            hypr.commands()
                .concat()
                .contains("keyword bindni , code:36, event, thalvi-enter"),
            "Enter still reaches the app, with Shift too"
        );
        writeln!(events, "custom>>thalvi-enter").unwrap();
        assert_eq!(enters.recv_timeout(WAIT), Ok(()));
        let position = |arg: &str| {
            let binds = hypr.binds.lock().unwrap();
            binds
                .iter()
                .position(|bind| bind["submap"] == LIST && bind["arg"] == arg)
        };
        assert!(
            position("thalvi-release-0") < position("reset"),
            "Hyprland looks at no bind after the one that leaves the submap"
        );

        for key in ListKey::ALL {
            writeln!(
                events,
                "custom>>thalvi-release-1\ncustom>>thalvi-list-{}\ncustom>>thalvi-release-0",
                key.name()
            )
            .unwrap();
            assert_eq!(received.recv_timeout(WAIT).unwrap(), Ok(key));
            assert_eq!(
                received.recv_timeout(WAIT).unwrap(),
                Err((0, crate::hold::HoldChange::Up))
            );
        }
        hypr.binds.lock().unwrap().clone_from(&users);
        events.write_all(b"configreloaded>>\n").unwrap();
        assert_eq!(reports.recv_timeout(WAIT).unwrap(), HoldReport::Working);
        assert_eq!(bound(), expected, "reloaded");

        drop(watch);
        assert_eq!(*hypr.binds.lock().unwrap(), users, "quit");
    }

    #[test]
    fn a_path_that_cannot_be_carried_in_a_bind_binds_nothing() {
        for exe in ["/opt/a;b/thalvi", "/opt/a\nb/thalvi"] {
            let hypr = Compositor::new(Vec::new());
            let (watch, _) = bind_keys(&hypr, &Installed::default(), exe, &defaults());
            let Err(HostError::Unsupported(reason)) = watch else {
                panic!("{exe:?} was bound");
            };
            assert!(
                reason.contains("cannot be used in a Hyprland bind"),
                "{reason}"
            );
            assert_eq!(hypr.commands(), Vec::<String>::new(), "{exe:?}");
        }
    }

    #[test]
    fn only_f1_to_f12_without_a_modifier_can_be_bound() {
        for (key, code) in [
            ("F1", Some("code:67")),
            ("F10", Some("code:76")),
            ("F11", Some("code:95")),
            ("F12", Some("code:96")),
            ("Alt+KeyZ", None),
            ("Ctrl+F9", None),
            ("Shift+F9", None),
            ("Win+F9", None),
            ("AltRight", None),
        ] {
            assert_eq!(check(&[hold(key)]).is_ok(), code.is_some(), "{key}");
            let hypr = Compositor::new(Vec::new());
            let (watch, _) = bind_keys(&hypr, &Installed::default(), EXE, &[hold(key)]);
            match watch {
                Ok(_) => assert_eq!(Some(hypr.bound()[0].0.as_str()), code, "{key}"),
                Err(error) => {
                    assert!(code.is_none(), "{key}: {error}");
                    assert_eq!(
                        error,
                        HostError::Unsupported(format!(
                            "Hyprland can bind only F1 to F12 without a modifier for the keys, not {key}."
                        ))
                    );
                    assert_eq!(hypr.commands(), Vec::<String>::new(), "{key}");
                }
            }
        }
    }

    #[test]
    fn dropping_the_watch_removes_the_binds_it_added_and_no_others() {
        let hypr = Compositor::new(vec![stranger("Q", 64, "kitty")]);
        let (watch, _) = bind_keys(&hypr, &Installed::default(), EXE, &defaults());
        assert_eq!(hypr.bound().len(), 5);
        drop(watch);
        assert_eq!(hypr.bound(), [("Q".to_owned(), false, "kitty".to_owned())]);
        assert_eq!(
            hypr.commands().last().map(String::as_str),
            Some("hyprctl --batch keyword unbind , code:75; keyword unbind , code:76")
        );
    }

    /// A user's binds on F9, and the spelling that leaves Thalvi.
    fn shared_f9() -> [(&'static str, Vec<serde_json::Value>, &'static str); 5] {
        let user = |key: &str| row(key, false, "exec", "obs");
        [
            ("key name", vec![user("F9")], "code:75"),
            (
                "release bind",
                vec![row("F9", true, "exec", "obs")],
                "code:75",
            ),
            ("lower case", vec![user("f9")], "code:75"),
            ("keycode", vec![user("code:75")], "F9"),
            ("keycode and name", vec![user("code:75"), user("F9")], "f9"),
        ]
    }

    #[test]
    fn a_user_bind_on_the_same_key_shares_it_and_survives_every_release() {
        let sorted = |mut binds: Vec<(String, bool, String)>| {
            binds.sort();
            binds
        };
        for (name, user, spelled) in shared_f9() {
            let users = Compositor::new(user.clone()).bound();
            let shared = || {
                let mut binds = users.clone();
                binds.extend([
                    (spelled.to_owned(), false, format!("'{EXE}' key 0 down")),
                    (spelled.to_owned(), true, format!("'{EXE}' key 0 up")),
                ]);
                sorted(binds)
            };
            let hypr = Compositor::new(user.clone());
            let installed = Installed::default();
            let (source, mut events, reports) = follow_start(&hypr, &installed, &[hold("F9")]);
            let watch = source.and_then(watching).unwrap();
            assert_eq!(sorted(hypr.bound()), shared(), "{name}");

            // A reload leaves only what the config binds.
            hypr.binds.lock().unwrap().clone_from(&user);
            events.write_all(b"configreloaded>>\n").unwrap();
            assert_eq!(reports.recv_timeout(WAIT).unwrap(), HoldReport::Working);
            assert_eq!(sorted(hypr.bound()), shared(), "{name}: reloaded");

            // The write row takes the key over, and its refused save gives it back.
            let (changed, _) = bind_keys(&hypr, &installed, EXE, &[hold("F8"), write("F9")]);
            assert!(changed.is_ok(), "{name}");
            drop(changed);
            assert_eq!(sorted(hypr.bound()), shared(), "{name}: change undone");
            *hypr.refuses.lock().unwrap() = Some("code:74");
            let (refused, _) = bind_keys(&hypr, &installed, EXE, &[write("F9"), hold("F8")]);
            assert!(refused.is_err(), "{name}");
            assert_eq!(sorted(hypr.bound()), shared(), "{name}: change refused");

            drop(watch);
            assert_eq!(hypr.bound(), users, "{name}: quit");
        }
    }

    #[test]
    fn a_user_bind_added_later_in_thalvis_spelling_is_never_unbound() {
        for (user, separable) in [("F9", true), ("f9", true), ("code:75", false)] {
            let hypr = Compositor::new(Vec::new());
            let installed = Installed::default();
            let (watch, notices) = bind_keys(&hypr, &installed, EXE, &[hold("F9")]);
            hypr.binds
                .lock()
                .unwrap()
                .push(row(user, false, "exec", "obs"));
            // An old bind that cannot go would start a second action beside the new one.
            let (changed, _) = bind_keys(&hypr, &installed, EXE, &[write("F8"), hold("F9")]);
            assert_eq!(
                changed.err(),
                (!separable).then(|| HostError::Unsupported(
                    "F9 is already bound in Hyprland. Pick another key or remove that bind."
                        .to_owned()
                )),
                "{user}"
            );
            drop(watch);
            let mut expected = if separable {
                Vec::new()
            } else {
                bound_by_thalvi(EXE, &[hold("F9")])
            };
            expected.push((user.to_owned(), false, "obs".to_owned()));
            let mut bound = hypr.bound();
            bound.sort();
            expected.sort();
            assert_eq!(bound, expected, "{user}");
            assert_eq!(
                notices.try_iter().any(|notice| notice
                    == "Thalvi could not remove its hold key binds from Hyprland: another bind also uses code:75. They stay until Hyprland reloads its config."),
                !separable,
                "{user}"
            );
        }
    }

    #[test]
    fn binds_an_earlier_thalvi_added_by_key_name_go_with_the_watch() {
        let hypr = Compositor::new(vec![
            row("F9", false, "exec", &format!("'{EXE}' key 0 down")),
            row("code:75", true, "exec", &format!("'{EXE}' key 0 up")),
        ]);
        let (watch, _) = bind_keys(&hypr, &Installed::default(), EXE, &[hold("F9")]);
        assert_eq!(hypr.bound().len(), 2, "both are adopted");
        drop(watch.unwrap());
        assert_eq!(hypr.bound(), []);
    }

    #[test]
    fn missing_programs_are_replaced_in_one_batch_including_adopted_pairs() {
        let gone = "/tmp/.mount_ThalviGone/usr/bin/thalvi-desktop";
        assert!(!Path::new(gone).exists());
        for (name, program, adopted) in [
            ("quoted", format!("'{gone}'"), false),
            ("bare", gone.to_owned(), false),
            (
                "escaped quote",
                "'/tmp/Thalvi gone'\\''s/thalvi-desktop'".to_owned(),
                false,
            ),
            ("adopted pair", format!("'{gone}'"), true),
        ] {
            let mut existing = vec![
                row("F9", false, "exec", &format!("{program} key 0 down")),
                row("F9", true, "exec", &format!("{program} key 0 up")),
                row("F10", false, "exec", &format!("{program} key 1 down")),
                row("F10", true, "exec", &format!("{program} key 1 up")),
            ];
            if adopted {
                existing.push(row("F9", false, "exec", &format!("'{EXE}' key 0 down")));
            }
            let hypr = Compositor::new(existing);
            let (watch, _) = bind_keys(&hypr, &Installed::default(), EXE, &defaults());
            assert!(watch.is_ok(), "{name}: dead binds must be replaced");
            assert_eq!(
                hypr.commands(),
                [
                    "hyprctl -j binds".to_owned(),
                    format!(
                        "hyprctl --batch keyword unbind , F9; keyword unbind , F10; keyword bind , code:75, exec, '{EXE}' key 0 down; keyword bindrti , code:75, exec, '{EXE}' key 0 up; keyword bind , code:76, exec, '{EXE}' key 1 down; keyword bindrti , code:76, exec, '{EXE}' key 1 up"
                    ),
                ],
                "{name}"
            );
            assert_eq!(hypr.bound(), bound_by_thalvi(EXE, &defaults()), "{name}");
            drop(watch);
            assert_eq!(hypr.bound(), [], "{name}: the watch owns the replacements");
        }

        // A crash left binds beside the user's: they go, unless that would take the user's too.
        for (user, leftover, left) in [
            ("F9", "code:75", 1),
            ("code:75", "F9", 1),
            ("code:75", "code:75", 2),
        ] {
            let hypr = Compositor::new(vec![
                row(user, false, "exec", "obs"),
                row(leftover, false, "exec", &format!("'{gone}' key 0 down")),
            ]);
            let (watch, _) = bind_keys(&hypr, &Installed::default(), EXE, &[hold("F9")]);
            assert_eq!(hypr.bound().len(), left + 2, "{user}, {leftover}");
            drop(watch.unwrap());
            assert_eq!(hypr.bound().len(), left, "{user}, {leftover}");
            assert_eq!(hypr.bound()[0].2, "obs", "{user}, {leftover}");
        }
    }

    #[test]
    fn an_existing_program_is_refused_without_promising_reload_removes_it() {
        // Quoted, a space and a backslash are part of the program's path.
        let path =
            std::env::temp_dir().join(format!("thalvi live\\program-{}", std::process::id()));
        std::fs::write(&path, "").unwrap();
        let command = format!("{} key 0 down", quoted(&path).unwrap());
        let hypr = Compositor::new(vec![row("F9", false, "exec", &command)]);
        let (watch, _) = bind_keys(&hypr, &Installed::default(), EXE, &defaults());
        std::fs::remove_file(path).unwrap();
        assert_eq!(watch.err(), Some(HostError::Unsupported(
            "Hyprland already binds F9 to Thalvi with binds this Thalvi did not add, so one press would start two holds. Remove the hold-start, hold-end, write-start, write-end and key lines from hyprland.conf, or quit the other Thalvi that holds them.".to_owned()
        )));
        assert_eq!(hypr.commands(), ["hyprctl -j binds"]);
        assert_eq!(hypr.bound().len(), 1);
    }

    #[test]
    fn a_key_that_cannot_be_shared_is_refused_and_nothing_is_bound() {
        let taken = |key: &str| {
            format!("{key} is already bound in Hyprland. Pick another key or remove that bind.")
        };
        let thalvi = |keys: &str| {
            format!(
                "Hyprland already binds {keys} to Thalvi with binds this Thalvi did not add, so one press would start two holds. Remove the hold-start, hold-end, write-start, write-end and key lines from hyprland.conf, or quit the other Thalvi that holds them."
            )
        };
        let every_spelling = |code: &str, name: &str| {
            [code, name, &name.to_ascii_lowercase()]
                .map(|key| row(key, false, "exec", "obs key 0 down"))
                .to_vec()
        };
        let cases = [
            (
                "user binds in every spelling of a key",
                every_spelling("code:75", "F9"),
                taken("F9"),
            ),
            (
                "user binds in every spelling of both keys",
                [
                    every_spelling("code:75", "F9"),
                    every_spelling("code:76", "F10"),
                ]
                .concat(),
                "F9 and F10 are already bound in Hyprland. Pick other keys or remove those binds."
                    .to_owned(),
            ),
            (
                "a hand-written line for another Thalvi command",
                vec![row("F9", false, "exec", "thalvi-desktop cancel")],
                taken("F9"),
            ),
            (
                "a bind of another dispatcher that names Thalvi",
                vec![row("F10", false, "event", "thalvi-blood-12-0-down")],
                taken("F10"),
            ),
            (
                "hand-written Thalvi binds on both keys",
                vec![
                    row("F9", false, "exec", "thalvi-desktop key 0 down"),
                    row("F10", false, "exec", "thalvi-desktop key 1 down"),
                ],
                thalvi("F9 and F10"),
            ),
            (
                "hand-written Thalvi binds",
                vec![
                    row("F9", false, "exec", "thalvi-desktop key 0 down"),
                    row("F9", true, "exec", "thalvi-desktop key 0 up"),
                ],
                thalvi("F9"),
            ),
            (
                "a hand-written Thalvi bind next to a key with no spelling left",
                [
                    vec![row("F9", false, "exec", "thalvi-desktop key 0 down")],
                    every_spelling("code:76", "F10"),
                ]
                .concat(),
                format!("{} {}", thalvi("F9"), taken("F10")),
            ),
        ];
        for (name, existing, notice) in cases {
            let hypr = Compositor::new(existing.clone());
            let (watch, _) = bind_keys(&hypr, &Installed::default(), EXE, &defaults());
            assert_eq!(watch.err(), Some(HostError::Unsupported(notice)), "{name}");
            assert_eq!(hypr.commands(), ["hyprctl -j binds"], "{name}");
            assert_eq!(hypr.binds.lock().unwrap().len(), existing.len(), "{name}");
        }
    }

    #[test]
    fn binds_that_do_not_fire_on_the_bare_key_are_no_conflict() {
        let hypr = Compositor::new(vec![
            stranger("F9", 64, "kitty"),
            stranger("F5", 0, "kitty"),
            stranger("code:74", 0, "kitty"),
        ]);
        let (watch, _) = bind_keys(&hypr, &Installed::default(), EXE, &defaults());
        assert!(watch.is_ok());
        assert_eq!(hypr.bound().len(), 3 + 4);
    }

    #[test]
    fn an_identical_bind_is_adopted_not_added_again_and_goes_with_the_watch() {
        let present = |key: &str, release: bool, action: &str| {
            row(key, release, "exec", &format!("'{EXE}' {action}"))
        };
        let add = |key: &str, release: bool, action: &str| {
            let bind = if release { "bindrti" } else { "bind" };
            format!("keyword {bind} , {key}, exec, '{EXE}' {action}")
        };
        let cases = [
            (
                "every bind",
                vec![
                    present("F9", false, "key 0 down"),
                    present("F9", true, "key 0 up"),
                    present("F10", false, "key 1 down"),
                    present("F10", true, "key 1 up"),
                ],
                vec![],
            ),
            (
                "the dictate key's pair",
                vec![
                    present("F9", false, "key 0 down"),
                    present("F9", true, "key 0 up"),
                ],
                vec![
                    add("code:76", false, "key 1 down"),
                    add("code:76", true, "key 1 up"),
                ],
            ),
            (
                "one bind of a pair",
                vec![present("F9", false, "key 0 down")],
                vec![
                    add("code:75", true, "key 0 up"),
                    add("code:76", false, "key 1 down"),
                    add("code:76", true, "key 1 up"),
                ],
            ),
        ];
        for (name, existing, added) in cases {
            let hypr = Compositor::new(existing);
            let (watch, _) = bind_keys(&hypr, &Installed::default(), EXE, &defaults());
            assert!(watch.is_ok(), "{name}");
            let mut expected = vec!["hyprctl -j binds".to_owned()];
            expected.extend(
                (!added.is_empty()).then(|| format!("hyprctl --batch {}", added.join("; "))),
            );
            assert_eq!(hypr.commands(), expected, "{name}");
            assert_eq!(hypr.bound().len(), 4, "{name}");
            drop(watch);
            assert_eq!(hypr.bound(), [], "{name}: adopted binds go with the watch");
        }
    }

    #[test]
    fn a_refused_bind_leaves_nothing_behind_and_says_what_hyprland_said() {
        let hypr = Compositor::new(Vec::new());
        *hypr.refuses.lock().unwrap() = Some("code:76");
        let (watch, _) = bind_keys(&hypr, &Installed::default(), EXE, &defaults());
        assert_eq!(
            watch.err(),
            Some(HostError::NothingTyped(
                "Hyprland would not bind the hold keys: invalid dispatcher.".to_owned()
            ))
        );
        assert_eq!(hypr.bound(), []);

        let failed = |reason: &str| CommandError::Failed {
            program: "hyprctl".to_owned(),
            reason: Some(reason.to_owned()),
        };
        let cases = [
            (
                "an unreadable bind list",
                "-j binds",
                Ok("not json".to_owned()),
                HostError::NothingTyped("The desktop returned an invalid bind list.".to_owned()),
            ),
            (
                "no hyprctl",
                "-j binds",
                Err(CommandError::NotInstalled("hyprctl".to_owned())),
                HostError::Unsupported("Desktop tool hyprctl is not installed.".to_owned()),
            ),
            (
                "a batch that cannot run",
                "--batch",
                Err(failed("socket closed")),
                HostError::NothingTyped(
                    "Hyprland would not bind the hold keys: Desktop tool hyprctl failed: socket closed."
                        .to_owned(),
                ),
            ),
            (
                "a batch with no answer",
                "--batch",
                Ok(String::new()),
                HostError::NothingTyped(
                    "Hyprland would not bind the hold keys: no answer.".to_owned(),
                ),
            ),
        ];
        for (name, command, reply, expected) in cases {
            let hypr = Compositor::new(Vec::new());
            hypr.overrides.lock().unwrap().push((command, reply));
            let (watch, _) = bind_keys(&hypr, &Installed::default(), EXE, &defaults());
            assert_eq!(watch.err(), Some(expected), "{name}");
            assert_eq!(hypr.bound(), [], "{name}");
        }

        // The binds stay in Hyprland when they cannot be removed, and the user is told.
        let hypr = Compositor::new(Vec::new());
        let (watch, notices) = bind_keys(&hypr, &Installed::default(), EXE, &defaults());
        hypr.overrides
            .lock()
            .unwrap()
            .push(("keyword unbind", Err(failed("socket closed"))));
        drop(watch);
        assert_eq!(hypr.bound().len(), 4);
        assert_eq!(
            notices.try_iter().last().as_deref(),
            Some(
                "Thalvi could not remove its hold key binds from Hyprland: Desktop tool hyprctl failed: socket closed. They stay until Hyprland reloads its config."
            )
        );
    }

    #[test]
    fn a_key_change_binds_the_new_keys_first_and_a_refused_change_keeps_the_old() {
        let installed = Installed::default();
        let hypr = Compositor::new(Vec::new());
        let (old, _) = bind_keys(&hypr, &installed, EXE, &defaults());
        let old = old.unwrap();

        // Dictation moves to F8; F10 stays the write key, so it stays bound when the old watch goes.
        let (new, _) = bind_keys(&hypr, &installed, EXE, &[hold("F8"), write("F10")]);
        let new = new.unwrap();
        assert_eq!(
            hypr.bound().len(),
            6,
            "the new keys are bound beside the old"
        );
        drop(old);
        assert_eq!(
            hypr.bound(),
            [
                ("code:76".to_owned(), false, format!("'{EXE}' key 1 down")),
                ("code:76".to_owned(), true, format!("'{EXE}' key 1 up")),
                ("code:74".to_owned(), false, format!("'{EXE}' key 0 down")),
                ("code:74".to_owned(), true, format!("'{EXE}' key 0 up")),
            ],
            "each key reports the row it is in the new list"
        );

        let toggle = || {
            KeyBind::new(
                Action::Dictate,
                KeyMode::Toggle,
                KeyName::parse("F8").unwrap(),
            )
        };
        let moved = [write("F10"), toggle()];
        let (changed, _) = bind_keys(&hypr, &installed, EXE, &moved);
        let changed = changed.unwrap();
        assert_eq!(hypr.bound(), bound_by_thalvi(EXE, &moved));
        // A failed save drops the proposed watcher and restores the previous mode and row order.
        drop(changed);
        let mut restored = hypr.bound();
        restored.sort();
        let mut expected = bound_by_thalvi(EXE, &[hold("F8"), write("F10")]);
        expected.sort();
        assert_eq!(restored, expected);

        // The rows change again and F9 is refused halfway: the batch had replaced F8 and F10, so their old binds come back.
        *hypr.refuses.lock().unwrap() = Some("code:75");
        let (refused, _) = bind_keys(
            &hypr,
            &installed,
            EXE,
            &[write("F10"), toggle(), hold("F9")],
        );
        assert!(refused.is_err());
        *hypr.refuses.lock().unwrap() = None;
        let mut restored = hypr.bound();
        restored.sort();
        assert_eq!(restored, expected);

        // Another Thalvi holds F7: the change is refused and the keys in use stay.
        let other = "thalvi-desktop key 0 down";
        hypr.binds
            .lock()
            .unwrap()
            .push(row("F7", false, "exec", other));
        let (refused, _) = bind_keys(&hypr, &installed, EXE, &[hold("F7"), write("F10")]);
        assert!(refused.is_err());
        assert_eq!(
            hypr.bound().len(),
            5,
            "the keys in use and the other Thalvi's bind"
        );
        drop(new);
        assert_eq!(hypr.bound(), [("F7".to_owned(), false, other.to_owned())]);
    }

    #[test]
    fn a_refused_bind_keeps_the_keys_an_earlier_watch_relies_on() {
        let installed = Installed::default();
        let hypr = Compositor::new(Vec::new());
        let (_earlier, _) = bind_keys(&hypr, &installed, EXE, &[hold("F9")]);
        // A reload dropped its binds before the watch could put them back.
        hypr.binds.lock().unwrap().clear();
        *hypr.refuses.lock().unwrap() = Some("code:76");

        let (later, _) = bind_keys(&hypr, &installed, EXE, &defaults());
        assert_eq!(
            later.err(),
            Some(HostError::NothingTyped(
                "Hyprland would not bind the hold keys: invalid dispatcher.".to_owned()
            ))
        );
        assert_eq!(hypr.bound(), bound_by_thalvi(EXE, &[hold("F9")]));
        assert_eq!(
            hypr.commands().last().map(String::as_str),
            Some("hyprctl --batch keyword unbind , code:76")
        );
    }

    #[test]
    fn dropping_a_watch_unbinds_its_keys_whichever_watch_goes_first() {
        for (first, second) in [(0, 1), (1, 0)] {
            let installed = Installed::default();
            let hypr = Compositor::new(Vec::new());
            let (dictation, _) = bind_keys(&hypr, &installed, EXE, &[hold("F9")]);
            let (writing, _) = bind_keys(&hypr, &installed, EXE, &[write("F8")]);
            let mut watches = [dictation.ok(), writing.ok()];
            drop(watches[first].take());
            let left = if second == 0 { hold("F9") } else { write("F8") };
            assert_eq!(
                hypr.bound(),
                bound_by_thalvi(EXE, &[left]),
                "{first} dropped first"
            );
            drop(watches[second].take());
            assert_eq!(hypr.bound(), [], "{second} dropped last");
        }
    }

    fn follow_start(
        hypr: &Compositor,
        installed: &Installed,
        keys: &[KeyBind],
    ) -> (
        Result<HoldSource, HostError>,
        UnixStream,
        mpsc::Receiver<HoldReport>,
    ) {
        let (hyprland, ours) = UnixStream::pair().unwrap();
        let (told, reports) = mpsc::channel();
        let source = bind(
            Arc::clone(&hypr.runner),
            installed.clone(),
            Path::new(EXE),
            keys,
            Events::on(ours),
            move |report| {
                let _ = told.send(report);
            },
        );
        (source, hyprland, reports)
    }

    #[test]
    fn a_refused_start_recovers_on_reload_and_reports_later_conflicts() {
        let conflict = row("F9", false, "exec", "thalvi-desktop key 0 down");
        let hypr = Compositor::new(vec![conflict.clone()]);
        let (source, mut events, reports) = follow_start(&hypr, &Installed::default(), &defaults());
        let Ok(HoldSource::Refused { reason, watch }) = source else {
            panic!("a refused start must keep following reloads");
        };
        assert!(
            reason
                .to_string()
                .contains("one press would start two holds")
        );
        assert_eq!(hypr.commands(), ["hyprctl -j binds"]);
        hypr.binds.lock().unwrap().clear();
        events.write_all(b"configreloaded>>\n").unwrap();
        assert_eq!(reports.recv_timeout(WAIT).unwrap(), HoldReport::Working);
        assert_eq!(hypr.bound(), bound_by_thalvi(EXE, &defaults()));
        // An already-bound watch reports success even if the compositor kept its binds.
        events.write_all(b"configreloaded>>\n").unwrap();
        assert_eq!(reports.recv_timeout(WAIT).unwrap(), HoldReport::Working);
        let before = hypr.commands().len();
        *hypr.binds.lock().unwrap() = vec![conflict];
        events.write_all(b"configreloaded>>\n").unwrap();
        assert_eq!(reports.recv_timeout(WAIT).unwrap(), HoldReport::Problem(
            "Hyprland already binds F9 to Thalvi with binds this Thalvi did not add, so one press would start two holds. Remove the hold-start, hold-end, write-start, write-end and key lines from hyprland.conf, or quit the other Thalvi that holds them. The hold keys will not work until that is fixed and Hyprland reloads its config again.".to_owned()
        ));
        assert_eq!(&hypr.commands()[before..], ["hyprctl -j binds"]);
        assert_eq!(hypr.bound().len(), 1);
        drop(watch);
        events.set_read_timeout(Some(WAIT)).unwrap();
        assert_eq!(events.read(&mut [0; 1]).unwrap(), 0);
    }

    #[test]
    fn dropping_a_never_bound_watch_leaves_the_earlier_watch_owning_its_keys() {
        let installed = Installed::default();
        let other = "thalvi-desktop key 0 down";
        let hypr = Compositor::new(vec![row("F7", false, "exec", other)]);
        let (earlier, _) = bind_keys(&hypr, &installed, EXE, &[hold("F9")]);
        let earlier = earlier.unwrap();
        let (source, mut events, reports) =
            follow_start(&hypr, &installed, &[hold("F9"), write("F7")]);
        let Ok(HoldSource::Refused { watch, .. }) = source else {
            panic!("a refused start must return its waiting watch");
        };
        let commands = hypr.commands();
        drop(watch);
        events.set_read_timeout(Some(WAIT)).unwrap();
        assert_eq!(events.read(&mut [0; 1]).unwrap(), 0);
        assert_eq!(
            reports.recv_timeout(WAIT),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
        assert_eq!(
            hypr.commands(),
            commands,
            "a never-bound watch unbinds nothing"
        );
        assert_eq!(hypr.bound().len(), 3, "the earlier watch still owns F9");
        drop(earlier);
        assert_eq!(hypr.bound(), [("F7".to_owned(), false, other.to_owned())]);
    }

    struct Following {
        watch: HoldWatch,
        /// Hyprland's end of the event socket.
        hyprland: UnixStream,
        notices: mpsc::Receiver<String>,
    }

    /// Binds `defaults()` with an event socket of its own, as Hyprland's is one.
    fn follow_events(hypr: &Compositor) -> Following {
        let (hyprland, ours) = UnixStream::pair().unwrap();
        let (told, notices) = mpsc::channel();
        let watch = bind(
            Arc::clone(&hypr.runner),
            Installed::default(),
            Path::new(EXE),
            &defaults(),
            Events::on(ours),
            move |notice| {
                if let HoldReport::Problem(notice) = notice {
                    let _ = told.send(notice);
                }
            },
        )
        .and_then(watching)
        .unwrap();
        Following {
            watch,
            hyprland,
            notices,
        }
    }

    #[test]
    fn a_reload_puts_the_binds_back_and_other_events_change_nothing() {
        let hypr = Compositor::new(Vec::new());
        let mut following = follow_events(&hypr);
        let batches = || {
            hypr.commands()
                .iter()
                .filter(|command| command.starts_with("hyprctl --batch keyword bind "))
                .count()
        };
        assert_eq!(batches(), 1);

        // Window titles in events need not be UTF-8, and an event can arrive in pieces.
        following
            .hyprland
            .write_all(b"activewindow>>kitty,caf\xe9 \xff\nworkspace>>2\nconfigrel")
            .unwrap();
        // Hyprland drops the runtime binds when it reloads.
        hypr.binds.lock().unwrap().clear();
        following
            .hyprland
            .write_all(b"oaded>>\nfocusedmon>>DP-1,2\n")
            .unwrap();
        // The stream ends after the events: the notice that tells so comes once they were handled.
        drop(following.hyprland);
        assert_eq!(
            following.notices.recv_timeout(WAIT).unwrap(),
            RELOADS_NOT_FOLLOWED
        );
        assert_eq!(batches(), 2, "the reload added the binds again, once");
        assert_eq!(hypr.bound().len(), 4);
        drop(following.watch);
        assert_eq!(hypr.bound(), []);
    }

    #[test]
    fn losing_the_event_socket_is_told_and_leaves_the_binds_working() {
        let hypr = Compositor::new(Vec::new());
        let (told, notices) = mpsc::channel();
        let watch = bind(
            Arc::clone(&hypr.runner),
            Installed::default(),
            Path::new(EXE),
            &defaults(),
            Err(io::ErrorKind::NotFound.into()),
            move |notice| {
                if let HoldReport::Problem(notice) = notice {
                    let _ = told.send(notice);
                }
            },
        )
        .and_then(watching)
        .unwrap();
        assert_eq!(notices.try_recv().unwrap(), RELOADS_NOT_FOLLOWED);
        assert_eq!(hypr.bound().len(), 4);
        drop(watch);
    }

    #[test]
    fn dropping_the_watch_ends_the_event_stream_without_telling_the_user() {
        let hypr = Compositor::new(Vec::new());
        let mut following = follow_events(&hypr);
        drop(following.watch);
        assert_eq!(hypr.bound(), []);
        // The socket was closed from our side, and the reading thread ended silently: every
        // sender of notices went with it.
        following.hyprland.set_read_timeout(Some(WAIT)).unwrap();
        assert_eq!(following.hyprland.read(&mut [0; 1]).unwrap(), 0);
        assert_eq!(
            following.notices.recv_timeout(WAIT),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }

    /// Binds the Control key `key` in `hypr` with no event stream, collecting what the user is told.
    fn bind_control_key(
        hypr: &Compositor,
        installed: &Installed,
        exe: &str,
        key: &str,
    ) -> (Result<HoldWatch, HostError>, mpsc::Receiver<String>) {
        let (told, notices) = mpsc::channel();
        let watch = bind_control(
            Arc::clone(&hypr.runner),
            installed.clone(),
            Path::new(exe),
            &KeyName::parse(key).unwrap(),
            Err(io::ErrorKind::NotFound.into()),
            move |notice| {
                if let HoldReport::Problem(notice) = notice {
                    let _ = told.send(notice);
                }
            },
        )
        .and_then(watching);
        (watch, notices)
    }

    #[test]
    fn the_control_key_binds_the_running_programs_control_toggle_on_its_press() {
        let hypr = Compositor::new(Vec::new());
        let (watch, _) = bind_control_key(&hypr, &Installed::default(), EXE, "F11");
        assert!(watch.is_ok());
        assert_eq!(
            hypr.commands(),
            [
                "hyprctl -j binds".to_owned(),
                format!("hyprctl --batch keyword bind , code:95, exec, '{EXE}' control-toggle"),
            ]
        );
        assert_eq!(
            hypr.bound(),
            [(
                "code:95".to_owned(),
                false,
                format!("'{EXE}' control-toggle")
            )]
        );
        drop(watch);
        assert_eq!(hypr.bound(), []);
        assert_eq!(
            hypr.commands().last().map(String::as_str),
            Some("hyprctl --batch keyword unbind , code:95")
        );
    }

    #[test]
    fn a_control_key_with_a_modifier_or_altgr_binds_nothing() {
        for key in ["Alt+KeyC", "Ctrl+F11", "AltRight"] {
            let hypr = Compositor::new(Vec::new());
            let (watch, _) = bind_control_key(&hypr, &Installed::default(), EXE, key);
            let Err(HostError::Unsupported(reason)) = watch else {
                panic!("{key} was bound");
            };
            assert_eq!(
                reason,
                format!(
                    "Hyprland can bind only F1 to F12 without a modifier for the keys, not {key}."
                )
            );
            assert_eq!(hypr.commands(), Vec::<String>::new(), "{key}");
        }
    }

    #[test]
    fn a_control_key_shares_the_users_bind_until_no_spelling_is_left() {
        let mut users = Vec::new();
        for (user, spelled) in [
            ("code:95", Some("F11")),
            ("F11", Some("f11")),
            ("f11", None),
        ] {
            users.push(row(user, false, "exec", "obs"));
            let hypr = Compositor::new(users.clone());
            let (watch, _) = bind_control_key(&hypr, &Installed::default(), EXE, "F11");
            assert_eq!(
                watch.as_ref().err(),
                spelled
                    .is_none()
                    .then(|| HostError::Unsupported(
                        "F11 is already bound in Hyprland. Pick another key or remove that bind."
                            .to_owned()
                    ))
                    .as_ref(),
                "{user}"
            );
            assert_eq!(
                hypr.bound().get(users.len()),
                spelled
                    .map(|key| (key.to_owned(), false, format!("'{EXE}' control-toggle")))
                    .as_ref(),
                "{user}"
            );
            drop(watch);
            assert_eq!(*hypr.binds.lock().unwrap(), users, "{user}");
        }
    }

    #[test]
    fn an_identical_control_bind_is_adopted_and_goes_with_the_watch() {
        let existing = row("F11", false, "exec", &format!("'{EXE}' control-toggle"));
        let hypr = Compositor::new(vec![existing]);
        let (watch, _) = bind_control_key(&hypr, &Installed::default(), EXE, "F11");
        assert!(watch.is_ok());
        assert_eq!(hypr.commands(), ["hyprctl -j binds".to_owned()]);
        assert_eq!(hypr.bound().len(), 1);
        drop(watch);
        assert_eq!(hypr.bound(), []);
    }

    #[test]
    fn a_leftover_control_bind_from_a_gone_program_is_replaced() {
        let gone = "/tmp/.mount_ThalviGone/usr/bin/thalvi-desktop";
        assert!(!Path::new(gone).exists());
        let hypr = Compositor::new(vec![row(
            "F11",
            false,
            "exec",
            &format!("'{gone}' control-toggle"),
        )]);
        let (watch, _) = bind_control_key(&hypr, &Installed::default(), EXE, "F11");
        assert!(watch.is_ok());
        assert_eq!(
            hypr.commands(),
            [
                "hyprctl -j binds".to_owned(),
                format!(
                    "hyprctl --batch keyword unbind , F11; keyword bind , code:95, exec, '{EXE}' control-toggle"
                ),
            ]
        );
        drop(watch);
        assert_eq!(hypr.bound(), []);
    }

    #[test]
    fn a_live_control_bind_this_thalvi_did_not_add_is_refused() {
        let hypr = Compositor::new(vec![row(
            "F11",
            false,
            "exec",
            "thalvi-desktop control-toggle",
        )]);
        let (watch, _) = bind_control_key(&hypr, &Installed::default(), EXE, "F11");
        assert_eq!(
            watch.err(),
            Some(HostError::Unsupported(
                "Hyprland already binds F11 to Thalvi with binds this Thalvi did not add, so one press would reach the running Thalvi twice. Remove the control-toggle lines from hyprland.conf, or quit the other Thalvi that holds them.".to_owned()
            ))
        );
        assert_eq!(hypr.commands(), ["hyprctl -j binds"]);
        assert_eq!(hypr.bound().len(), 1);
    }

    #[test]
    fn a_config_reload_puts_the_control_bind_back() {
        let hypr = Compositor::new(Vec::new());
        let (mut hyprland, ours) = UnixStream::pair().unwrap();
        let (told, reports) = mpsc::channel();
        let watch = bind_control(
            Arc::clone(&hypr.runner),
            Installed::default(),
            Path::new(EXE),
            &KeyName::parse("F11").unwrap(),
            Events::on(ours),
            move |report| {
                let _ = told.send(report);
            },
        )
        .and_then(watching)
        .unwrap();
        assert_eq!(
            hypr.bound(),
            [(
                "code:95".to_owned(),
                false,
                format!("'{EXE}' control-toggle")
            )]
        );
        hypr.binds.lock().unwrap().clear();
        hyprland.write_all(b"configreloaded>>\n").unwrap();
        assert_eq!(reports.recv_timeout(WAIT).unwrap(), HoldReport::Working);
        assert_eq!(
            hypr.bound(),
            [(
                "code:95".to_owned(),
                false,
                format!("'{EXE}' control-toggle")
            )]
        );
        drop(watch);
        assert_eq!(hypr.bound(), []);
    }

    #[test]
    fn the_event_socket_is_read_in_whole_lines_and_closing_it_ends_the_wait() {
        let dir = std::env::temp_dir().join(format!("thalvi-hold-binds-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join(".socket2.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let events = Events::connect(&socket).unwrap();
        let (mut hyprland, _) = listener.accept().unwrap();
        hyprland.write_all(b"configrel").unwrap();
        hyprland
            .write_all(b"oaded>>\nworkspace>>1\nconfigreloaded>>\n")
            .unwrap();

        let (reloads, counted) = mpsc::channel();
        let Events { reader, close, .. } = events;
        let (ended, ending) = mpsc::channel();
        std::thread::spawn(move || {
            follow(reader, || reloads.send(()).unwrap(), |_| {});
            ended.send(()).unwrap();
        });
        assert_eq!(counted.recv_timeout(WAIT), Ok(()));
        assert_eq!(counted.recv_timeout(WAIT), Ok(()));
        // Hyprland sends nothing more and keeps the socket open: only closing it ends the read.
        close();
        assert_eq!(ending.recv_timeout(WAIT), Ok(()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
