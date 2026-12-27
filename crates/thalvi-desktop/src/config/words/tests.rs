//! The merge examples other apps share, random edits on three computers, and what a file must hold.

use proptest::prelude::*;
use serde_json::{Value, json};

use super::*;
use crate::host::WindowApp;
use crate::replacements::{AppContext, format_final};

const NOW: u64 = 1_798_290_000_000;

fn example(name: &str) -> Value {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/words");
    serde_json::from_slice(&std::fs::read(folder.join(name)).unwrap()).unwrap()
}

fn book(json: &Value) -> Book {
    Book::parse(json.to_string().as_bytes()).unwrap()
}

fn records(book: &Book) -> Value {
    let file: Value = serde_json::from_str(&book.to_json().unwrap()).unwrap();
    file["records"].clone()
}

fn config(json: &Value) -> DesktopConfig {
    DesktopConfig::from_json_str(&json.to_string()).unwrap()
}

/// Every order of the first `count` numbers.
fn orders(count: usize) -> Vec<Vec<usize>> {
    if count == 0 {
        return vec![Vec::new()];
    }
    orders(count - 1)
        .into_iter()
        .flat_map(|order| {
            (0..count).map(move |at| {
                let mut order = order.clone();
                order.insert(at, count - 1);
                order
            })
        })
        .collect()
}

/// The copies merged in `order`, as the first of them holds the result: all in one read, one after
/// another, and with the others merged into each other before the first reads them.
fn merged(copies: &[Book], order: &[usize]) -> [Book; 3] {
    let copies: Vec<Book> = order.iter().map(|&at| copies[at].clone()).collect();
    let (first, others) = copies.split_first().unwrap();
    let mut results = [first.clone(), first.clone(), first.clone()];
    results[0].merge(others.to_vec());
    for other in others {
        results[1].merge([other.clone()]);
    }
    let mut second = others[0].clone();
    second.merge(others[1..].to_vec());
    results[2].merge([second]);
    results
}

#[test]
fn every_example_merges_to_its_result_in_any_order() {
    for name in [
        "different-entries.json",
        "newest-wins.json",
        "equal-times.json",
        "same-thing-twice.json",
        "one-of-two-deleted.json",
        "deleted-stays-deleted.json",
        "over-the-limit.json",
    ] {
        let example = example(name);
        let copies: Vec<Book> = example["copies"]
            .as_array()
            .unwrap()
            .iter()
            .map(book)
            .collect();
        for order in orders(copies.len()) {
            for once in merged(&copies, &order) {
                assert_eq!(
                    records(&once),
                    example["merged"],
                    "{name} in order {order:?}"
                );
                let mut shown = config(&json!({}));
                once.show_in(&mut shown);
                assert_eq!(
                    json!({
                        "phrases": shown.stt.phrases.phrases(),
                        "replacements": shown.stt.replacements.rules(),
                    }),
                    example["shown"],
                    "{name}"
                );
                let mut again = once.clone();
                again.merge(copies.clone());
                assert_eq!(
                    again, once,
                    "{name}: merging the same copies again changes nothing"
                );
            }
        }
    }
}

#[test]
fn a_list_over_its_limit_uses_the_oldest_entries_and_keeps_the_rest() {
    let mut book = book(&json!({
        "version": 1, "device": "0".repeat(32), "records": example("over-the-limit.json")["merged"],
    }));
    let mut before = config(&json!({}));
    book.show_in(&mut before);
    let words = |config: &DesktopConfig| config.stt.phrases.phrases().to_vec();
    let numbered = |from: usize, to: usize| -> Vec<String> {
        (from..=to).map(|number| format!("word {number}")).collect()
    };
    assert_eq!(words(&before), numbered(1, 100));
    let said = book.over_limit().unwrap();
    assert_eq!(
        said,
        "Not in use: 30 from the word list, which uses its oldest 100, and 0 from the replacements, which use their oldest 1000. Remove others to use them."
    );

    let mut after = before.clone();
    after.stt.phrases = WordList::new(numbered(2, 100)).unwrap();
    book.edit(&before, &after, NOW).unwrap();
    book.show_in(&mut after);
    assert_eq!(
        words(&after),
        numbered(2, 101),
        "a removal deletes only its own entry, and the next one moves up"
    );
    assert!(book.over_limit().unwrap().contains("29 from the word list"));
}

#[test]
fn an_edit_changes_only_the_entries_that_differ_and_is_stamped_after_them() {
    let mut book = Book::new().unwrap();
    let mut before = config(&json!({"stt": {
        "phrases": ["Thalvi", "Cybrex2"],
        "replacements": [{"heard": "neon", "written": "Gemini"}, {"heard": "get hub", "written": "GitHub"}],
    }}));
    book.import(&before, NOW).unwrap();
    let old = book.clone();
    book.show_in(&mut before);
    let mut after = config(&json!({"stt": {
        "phrases": ["Cybrex2", "Kubernetes"],
        "replacements": [{"heard": "Neon", "written": "Gemini 4"}, {"heard": "get hub", "written": "GitHub"}],
    }}));
    // The clock is an hour behind the one that made the entries.
    book.edit(&before, &after, NOW - 3_600_000).unwrap();
    book.show_in(&mut after);

    let changes: Vec<(String, u64, bool)> = book
        .records
        .values()
        .filter(|record| old.records.get(&record.id) != Some(record))
        .map(|record| {
            let known = old.records.get(&record.id);
            assert!(known.is_none_or(|known| known.created == record.created));
            let what = match &record.entry {
                Entry::Word(word) => word.clone(),
                Entry::Replacement(rule) => format!("{} → {}", rule.heard, rule.written),
                Entry::AppName { app, .. } => app.clone(),
            };
            let later = known.map_or(0, |known| record.changed - known.changed);
            (what, later, record.deleted)
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    assert_eq!(
        changes,
        [
            ("Kubernetes".to_owned(), 0, false),
            ("Neon → Gemini 4".to_owned(), 1, false),
            ("Thalvi".to_owned(), 1, true),
        ]
    );
}

#[test]
fn a_file_is_read_whole_or_refused_with_the_reason() {
    let word = json!({"id": "1".repeat(32), "created": 1, "changed": 1, "deleted": false, "kind": "word", "word": "Thalvi"});
    let with = |change: &Value| {
        let mut record = word.clone();
        for (key, value) in change.as_object().unwrap() {
            record[key] = value.clone();
        }
        json!({"version": 1, "device": "a".repeat(32), "records": [word, record]}).to_string()
    };
    let good = with(&json!({}));
    assert!(Book::parse(good.as_bytes()).is_ok());
    let fields = "a record misses a field of its kind or has one of another kind";
    for (file, reason) in [
        (good[..good.len() / 2].to_owned(), "incomplete or damaged"),
        (String::new(), "incomplete or damaged"),
        (
            json!({"version": 2, "device": "a", "entries": {}}).to_string(),
            "format version 2, and this Thalvi reads version 1; update Thalvi",
        ),
        (
            with(&json!({"id": "A".repeat(32)})),
            "32 lowercase hex digits",
        ),
        (with(&json!({"id": "12"})), "32 lowercase hex digits"),
        (with(&json!({"changed": -1})), "invalid value"),
        (with(&json!({"color": "red"})), "unknown field `color`"),
        (with(&json!({"kind": "sound"})), "unknown variant `sound`"),
        (with(&json!({"word": "x".repeat(41)})), "1 to 40 characters"),
        (with(&json!({"heard": "a"})), fields),
        (with(&json!({"kind": "replacement"})), fields),
        (
            with(&json!({"kind": "app-name", "word": null, "app": "T3 Code"})),
            fields,
        ),
        (
            with(
                &json!({"kind": "app-name", "word": null, "app": "T3 Code", "class": "a", "executable": "b"}),
            ),
            fields,
        ),
        (
            with(&json!({"kind": "app-name", "word": null, "app": " ", "class": "a"})),
            "an app name must not be blank",
        ),
        (
            with(&json!({"kind": "replacement", "word": null, "heard": "", "written": "a"})),
            "Heard phrases must be 1 to 60 characters",
        ),
    ] {
        let error = Book::parse(file.as_bytes()).unwrap_err().to_string();
        assert!(error.contains(reason), "{file}\n{error}");
    }
}

/// The file a computer with Linux wrote, on every desktop: CI runs this on Windows too.
#[test]
fn a_replacement_from_linux_applies_in_the_app_under_its_name_on_each_desktop() {
    let linux = book(&example(
        "thalvi-words-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.json",
    ));
    let mut here = Book::new().unwrap();
    here.merge([linux]);
    for apps in [
        json!({}),
        json!({"t3 code": {"executables": ["t3.exe"], "input_keys": ["ctrl", "l"]}}),
    ] {
        let mut config = config(&json!({"apps": apps}));
        here.show_in(&mut config);
        let known = config.known_apps();
        assert_eq!(known.len(), 1, "{known:?}");
        assert_eq!(
            known.values().all(|app| app.shortcut.is_some()),
            !config.apps.is_empty(),
            "the shortcut stays the one set here"
        );
        for (window, expected) in [
            ("T3 Code (Nightly).exe", "ask Gemini 4 Neon in Antigravity"),
            ("t3-code", "ask Gemini 4 Neon in Antigravity"),
            ("notepad.exe", "ask Neon"),
        ] {
            let text = format_final(
                "ask Neon".to_owned(),
                &config.stt.replacements,
                false,
                crate::spoken::Options::default(),
                None,
                &[],
                &AppContext {
                    window: Some(&WindowApp::new(window, "")),
                    apps: &known,
                },
            );
            assert_eq!(text.text, expected, "{window} with {apps}");
        }
        let again = serde_json::to_string(&config).unwrap();
        assert_eq!(
            DesktopConfig::from_form(&again, &config.stt.app_names).unwrap(),
            config,
            "a later save accepts the app another computer named"
        );
    }
}

#[test]
fn an_app_gets_the_names_of_both_computers_and_a_removed_one_stays_away() {
    let rule = json!([{"heard": "neon", "written": "Gemini", "app": "T3 Code"}]);
    let linux = config(&json!({
        "stt": {"replacements": rule},
        "apps": {"T3 Code": {"classes": ["t3-code", "t3"]}, "Unused": {"classes": ["unused"]}},
    }));
    let windows =
        config(&json!({"apps": {"t3 code": {"executables": ["T3 Code.exe"], "classes": ["t3"]}}}));
    let names = |book: &Book| -> Vec<String> {
        let live = book.live();
        let mut names: Vec<String> = live
            .iter()
            .filter_map(|record| match &record.entry {
                Entry::AppName {
                    name: AppName::Class(name) | AppName::Executable(name),
                    ..
                } => Some(name.clone()),
                Entry::Word(_) | Entry::Replacement(_) => None,
            })
            .collect();
        names.sort();
        names
    };
    let (mut one, mut two) = (Book::new().unwrap(), Book::new().unwrap());
    one.import(&linux, NOW).unwrap();
    assert_eq!(
        names(&one),
        ["t3", "t3-code"],
        "only apps in use have names"
    );
    two.merge([one.clone()]);
    two.add_app_names(&windows.apps, NOW + 1).unwrap();
    assert_eq!(names(&two), ["T3 Code.exe", "t3", "t3-code"]);

    // One removes a name the other also has among its own apps.
    let mut fewer = linux.clone();
    fewer.apps.get_mut("T3 Code").unwrap().classes.pop();
    one.edit(&linux, &fewer, NOW + 2).unwrap();
    two.merge([one.clone()]);
    two.add_app_names(&windows.apps, NOW + 3).unwrap();
    assert_eq!(names(&two), ["T3 Code.exe", "t3-code"]);

    // Taking the app away and setting it up again later gives its names back.
    let mut none = linux.clone();
    none.apps.clear();
    none.stt.replacements = Replacements::default();
    one.edit(&fewer, &none, NOW + 4).unwrap();
    assert_eq!(names(&one), Vec::<String>::new());
    let mut app_only = linux.clone();
    app_only.stt.replacements = Replacements::default();
    one.edit(&none, &app_only, NOW + 5).unwrap();
    one.edit(&app_only, &linux, NOW + 6).unwrap();
    assert_eq!(names(&one), ["t3", "t3-code"]);
}

/// One computer: its records, the settings they show in, and how far its clock is off.
#[derive(Clone)]
struct Computer {
    book: Book,
    config: DesktopConfig,
    clock_off: u64,
}

#[derive(Clone, Debug)]
enum Step {
    /// Adds the word, or removes it when it is in the list.
    Word(usize),
    /// Writes the replacement for a phrase this way, or removes it.
    Replacement(usize, Option<usize>),
    /// Reads the copies of these computers.
    Sync(Vec<usize>),
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        3 => (0..4_usize).prop_map(Step::Word),
        3 => (0..4_usize, proptest::option::weighted(0.7, 0..5_usize))
            .prop_map(|(heard, written)| Step::Replacement(heard, written)),
        2 => proptest::collection::vec(0..3_usize, 1..3).prop_map(Step::Sync),
    ]
}

/// The live entries by what they are about.
fn live(book: &Book) -> BTreeMap<Thing, Entry> {
    let live = book.live();
    let entries: BTreeMap<_, _> = live
        .iter()
        .map(|record| (record.entry.thing(), record.entry.clone()))
        .collect();
    assert_eq!(live.len(), entries.len(), "no entry shows twice");
    entries
}

proptest! {
    #[test]
    fn random_edits_on_three_computers_merge_to_one_result_in_any_order(
        steps in proptest::collection::vec((0..3_usize, 1..5_000_u64, step()), 1..60),
        clocks_off in prop_oneof![Just([0, 0, 0]), prop::array::uniform3(0..100_000_000_u64)],
    ) {
        let mut computers = clocks_off.map(|clock_off| Computer {
            book: Book::new().unwrap(),
            config: config(&json!({})),
            clock_off,
        });
        let mut time = NOW;
        let mut last_set: BTreeMap<Thing, Option<Entry>> = BTreeMap::new();
        for (at, wait, step) in steps {
            time += wait;
            if let Step::Sync(others) = step {
                let copies: Vec<Book> = others.iter().map(|&other| computers[other].book.clone()).collect();
                let Computer { book, config, .. } = &mut computers[at];
                book.merge(copies);
                book.show_in(config);
                continue;
            }
            let Computer { book, config, clock_off } = &mut computers[at];
            let mut after = config.clone();
            let (thing, entry) = match step {
                Step::Word(word) => {
                    let word = format!("word {word}");
                    let mut words = config.stt.phrases.phrases().to_vec();
                    let had = words.contains(&word);
                    if had { words.retain(|known| *known != word) } else { words.push(word.clone()) }
                    after.stt.phrases = WordList::new(words).unwrap();
                    (Thing::Word(word.clone()), (!had).then_some(Entry::Word(word)))
                }
                Step::Replacement(heard, written) => {
                    let mut rules = config.stt.replacements.rules().to_vec();
                    let rule = Replacement::try_from(FileReplacement {
                        heard: format!("heard {heard}"),
                        written: format!("written {}", written.unwrap_or_default()),
                        app: None,
                    }).unwrap();
                    rules.retain(|known| known.folded != rule.folded);
                    let entry = Entry::Replacement(rule.clone());
                    if written.is_some() { rules.push(rule) }
                    after.stt.replacements = Replacements::first(rules.into_iter());
                    (entry.thing(), written.map(|_| entry))
                }
                Step::Sync(_) => continue,
            };
            // Writing the same value again is no change.
            if live(book).get(&thing) != entry.as_ref() {
                last_set.insert(thing, entry);
            }
            book.edit(config, &after, time - *clock_off).unwrap();
            book.show_in(&mut after);
            *config = after;
        }

        let copies = computers.map(|computer| computer.book);
        let [one, ..] = merged(&copies, &[0, 1, 2]);
        for order in orders(3) {
            for other in merged(&copies, &order) {
                prop_assert_eq!(records(&other), records(&one));
            }
        }
        // An entry is live exactly when the newest version of one of its records is.
        let mut newest: BTreeMap<Id, &Record> = BTreeMap::new();
        for record in copies.iter().flat_map(|copy| copy.records.values()) {
            let known = newest.entry(record.id).or_insert(record);
            if record.replaces(known) {
                *known = record;
            }
        }
        let expected: BTreeSet<Thing> = newest
            .values()
            .filter(|record| !record.deleted)
            .map(|record| record.entry.thing())
            .collect();
        let shown = live(&one);
        prop_assert_eq!(&shown.keys().cloned().collect::<BTreeSet<_>>(), &expected);
        // With right clocks, what a user set last on any computer is what all of them show.
        if clocks_off == [0, 0, 0] {
            for (thing, entry) in last_set {
                if let Some(entry) = entry {
                    prop_assert_eq!(shown.get(&thing), Some(&entry));
                }
            }
        }
        // However the computers go on reading each other, they end up with the same records.
        let mut late = copies.clone();
        late[2].merge([copies[0].clone()]);
        late[1].merge([late[2].clone()]);
        late[0].merge([late[1].clone()]);
        late[2].merge([late[1].clone()]);
        late[1].merge([late[0].clone()]);
        prop_assert_eq!(records(&late[0]), records(&late[1]));
        prop_assert_eq!(records(&late[1]), records(&late[2]));
    }
}
