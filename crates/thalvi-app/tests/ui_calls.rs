//! What the Settings window calls and listens to exists on the Rust side under the names and argument keys it uses.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

fn source(path: &str) -> std::io::Result<String> {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(path))
}

/// `text` from just after `open` to its matching `close`, where `open` was the character before `text`.
fn until_closed(text: &str, open: char, close: char) -> Option<&str> {
    let mut depth = 1;
    for (at, c) in text.char_indices() {
        if c == open {
            depth += 1;
        } else if c == close {
            depth -= 1;
            if depth == 0 {
                return Some(&text[..at]);
            }
        }
    }
    None
}

/// Splits on the commas outside any `<>`, `()` or `[]`.
fn top_level(list: &str) -> Vec<&str> {
    let (mut parts, mut depth, mut start) = (Vec::new(), 0, 0);
    for (at, c) in list.char_indices() {
        match c {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(&list[start..at]);
                start = at + 1;
            }
            _ => {}
        }
    }
    parts.push(&list[start..]);
    parts
        .into_iter()
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect()
}

fn camel(snake: &str) -> String {
    let mut words = snake.split('_');
    let first = words.next().unwrap_or_default().to_owned();
    words.fold(first, |mut name, word| {
        let mut chars = word.chars();
        name.extend(chars.next().map(|c| c.to_ascii_uppercase()));
        name.push_str(chars.as_str());
        name
    })
}

/// Each `#[tauri::command]` in `source` and the keys its arguments take from JavaScript, or `None` if one can't be read.
fn commands(source: &str) -> Option<BTreeMap<String, BTreeSet<String>>> {
    source
        .split("#[tauri::command")
        .skip(1)
        .map(|item| {
            let (_, rest) = item.split_once("fn ")?;
            let (name, rest) = rest.split_once('(')?;
            let keys = top_level(until_closed(rest, '(', ')')?)
                .into_iter()
                .map(|param| {
                    let (name, kind) = param.split_once(':')?;
                    let kind = kind.trim();
                    let injected = ["State<", "AppHandle", "Window", "WebviewWindow"]
                        .iter()
                        .any(|tauri| {
                            kind.starts_with(tauri) || kind.starts_with(&format!("tauri::{tauri}"))
                        });
                    Some((!injected).then(|| camel(name.trim().trim_start_matches("mut "))))
                })
                .collect::<Option<Vec<_>>>()?
                .into_iter()
                .flatten()
                .collect();
            Some((name.trim().to_owned(), keys))
        })
        .collect()
}

#[test]
fn every_call_the_settings_window_makes_reaches_a_registered_command_with_its_arguments() {
    let commands: BTreeMap<_, _> = ["src/commands.rs", "src/commands/history.rs"]
        .into_iter()
        .flat_map(|path| commands(&source(path).unwrap()).unwrap())
        .collect();
    let app = source("src/app.rs").unwrap();
    let handler: BTreeSet<String> = top_level(
        until_closed(
            app.split("tauri::generate_handler![").nth(1).unwrap(),
            '[',
            ']',
        )
        .unwrap(),
    )
    .into_iter()
    .map(|path| {
        path.trim_start_matches("commands::")
            .trim_start_matches("history::")
            .to_owned()
    })
    .collect();
    assert_eq!(
        handler,
        commands.keys().cloned().collect(),
        "every command is registered, and only commands"
    );

    let ui = source("ui/src/tauri.ts").unwrap();
    let calls: BTreeMap<String, BTreeSet<String>> = ui
        .split("invoke")
        .skip(1)
        .filter_map(|call| {
            let call = call.strip_prefix('<').map_or(call, |typed| {
                typed.split_once(">(").map_or(typed, |(_, rest)| rest)
            });
            let call = call.strip_prefix('(').unwrap_or(call);
            let (name, rest) = call.strip_prefix('"')?.split_once('"')?;
            let keys = match rest.trim_start().strip_prefix(',') {
                Some(arguments) => top_level(
                    until_closed(arguments.trim_start().strip_prefix('{').unwrap(), '{', '}')
                        .unwrap(),
                )
                .into_iter()
                .map(|key| key.split(':').next().unwrap_or(key).trim().to_owned())
                .collect(),
                None => BTreeSet::new(),
            };
            Some((name.to_owned(), keys))
        })
        .collect();
    assert_eq!(
        calls, commands,
        "the window invokes each command once, by its name, with the keys it takes"
    );
}

#[test]
fn every_event_the_settings_window_listens_to_is_one_the_app_emits() {
    let names = |text: &str| -> BTreeSet<String> {
        text.split("\"thalvi://")
            .skip(1)
            .filter_map(|rest| rest.split('"').next())
            .map(str::to_owned)
            .collect()
    };
    let mut emitted = BTreeSet::new();
    let mut folders = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                emitted.extend(names(&std::fs::read_to_string(path).unwrap()));
            }
        }
    }
    let heard = names(&source("ui/src/tauri.ts").unwrap());
    assert!(!heard.is_empty());
    assert!(
        heard.is_subset(&emitted),
        "the window listens for {:?}, which the app never emits",
        heard.difference(&emitted).collect::<Vec<_>>()
    );
}
