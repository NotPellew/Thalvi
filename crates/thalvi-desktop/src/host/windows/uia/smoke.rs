//! Exercise real `WinForms` and Chromium accessibility providers in the Windows desktop gate.

use super::*;
use crate::host::uia::Confirmation;
use crate::host::uia::{Action, Effect, Outcome, Query, Scope, connect};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command};
use std::sync::Arc;
use windows::Win32::UI::Accessibility::{UIA_EditControlTypeId, UIA_GroupControlTypeId};

struct Fixture(Child);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn ready(client: &mut dyn Client, title: &str, query: &Query) -> (isize, Vec<Element>) {
    let until = Instant::now() + Duration::from_secs(30);
    let mut prepared = None;
    let mut last = "window not found".to_owned();
    while Instant::now() < until {
        let Some(window) = Real.top_level_windows().into_iter().find(|w| {
            let caption = Real.title(*w);
            if query.scope == Scope::Document {
                caption.starts_with(title)
            } else {
                caption == title
            }
        }) else {
            std::thread::yield_now();
            continue;
        };
        if prepared != Some(window) {
            match client.prepare(window) {
                Ok(()) => prepared = Some(window),
                Err(error @ (Error::Timeout | Error::Provider)) => {
                    last = format!("prepare: {error:?}");
                    continue;
                }
                Err(error) => panic!("{title} prepare: {error:?}"),
            }
        }
        match client.observe(window, query.clone(), Arc::new(|| false)) {
            Ok(elements) => {
                let button = elements.iter().any(|e| e.name == "Advance");
                let label = elements.iter().any(|e| e.name == "Count 0");
                let edit = elements.iter().any(|e| e.role == UIA_EditControlTypeId.0);
                if button && label && edit {
                    return (window, elements);
                }
                last = format!(
                    "{} controls, button={button}, label={label}, edit={edit}",
                    elements.len()
                );
            }
            Err(error) => {
                if error == Error::Timeout {
                    prepared = None;
                }
                last = format!("observe: {error:?}");
            }
        }
    }
    panic!("{title} did not become accessible: {last}");
}

fn exercise(title: &str, scope: Scope) {
    let edge = scope == Scope::Document;
    let mut client = connect(|_| {}).unwrap();
    let query = Query {
        scope,
        depth: if edge { 24 } else { 5 },
        count: 64,
    };
    let (window, elements) = ready(&mut *client, title, &query);
    let find = |name: &str| {
        elements
            .iter()
            .find(|e| e.name == name)
            .unwrap()
            .handle
            .clone()
    };
    let button = find("Advance");
    let label = find("Count 0");
    let edit = elements
        .iter()
        .find(|e| e.role == UIA_EditControlTypeId.0)
        .unwrap()
        .handle
        .clone();
    let value = "fixture value".to_owned();
    assert!(matches!(
        client.act(
            edit.clone(),
            Action::SetValue(value.clone()),
            Effect::Value(edit, value),
            Arc::new(|| false)
        ),
        Outcome::Applied(_)
    ));
    assert_eq!(
        client.act(
            button.clone(),
            Action::Invoke,
            Effect::Name(label.clone(), "Count 0".into()),
            Arc::new(|| false)
        ),
        Outcome::NotDispatched(Error::AlreadySatisfied)
    );
    let mut times = Vec::new();
    let mut reads = 0;
    for n in 1..=21 {
        let start = Instant::now();
        let result = client.act(
            button.clone(),
            Action::Invoke,
            Effect::Name(label.clone(), format!("Count {n}")),
            Arc::new(|| false),
        );
        let elapsed = start.elapsed().as_micros();
        assert!(
            matches!(result, Outcome::Applied(_)),
            "{title} invocation {n}: {result:?}"
        );
        if result == Outcome::Applied(Confirmation::Read) {
            reads += 1;
        }
        if n > 1 {
            times.push(elapsed);
        }
    }
    let final_state = client
        .observe(window, query.clone(), Arc::new(|| false))
        .unwrap();
    assert!(final_state.iter().any(|e| e.name == "Count 21"));
    assert!(
        final_state
            .iter()
            .any(|e| e.value.as_deref() == Some("fixture value"))
    );
    check_rebinding(&mut *client, window, query, button, &final_state, edge);
    times.sort_unstable();
    writeln!(
        std::io::stderr(),
        "{title} warm invoke through confirmation, n=20, microseconds p50={} p95={} ({reads} read confirmations including warm-up)",
        times[9],
        times[18]
    )
    .unwrap();
}

fn check_rebinding(
    client: &mut dyn Client,
    window: isize,
    query: Query,
    button: Handle,
    elements: &[Element],
    edge: bool,
) {
    let label = elements.iter().find(|e| e.name == "Count 21").unwrap();
    let result = client.act(
        button.clone(),
        Action::Invoke,
        Effect::Name(label.handle.clone(), "Count 22".into()),
        Arc::new(|| false),
    );
    if edge {
        assert!(
            matches!(result, Outcome::Applied(_)),
            "unique button: {result:?}"
        );
        let duplicated = client.observe(window, query, Arc::new(|| false)).unwrap();
        assert_eq!(duplicated.iter().filter(|e| e.name == "Advance").count(), 2);
        let current = duplicated.iter().find(|e| e.name == "Count 22").unwrap();
        assert_eq!(
            client.act(
                button,
                Action::Invoke,
                Effect::Name(current.handle.clone(), "Count 23".into()),
                Arc::new(|| false)
            ),
            Outcome::NotDispatched(Error::Missing)
        );
    } else {
        assert_eq!(
            result,
            Outcome::Applied(Confirmation::Read),
            "silent accessible-name change"
        );
    }
}

fn serve(mut stream: TcpStream) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut headers = BufReader::new(&stream).lines();
    let Some(request) = headers.next() else {
        return Ok(());
    };
    let request = request?;
    for line in headers {
        if line?.is_empty() {
            break;
        }
    }
    if !request.starts_with("GET / ") {
        return stream.write_all(b"HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\n");
    }
    let page = r#"<title>Thalvi UIA Edge fixture</title>
            <input aria-label="Entry">
            <button onclick="advance()">Advance</button>
            <span role="group" aria-label="Count 0">Counter</span>
            <script>
                const button = document.querySelector('button');
                for (let i = 0; i < 17; i++) {
                    const group = document.createElement('div');
                    group.setAttribute('role', 'group');
                    group.setAttribute('aria-label', 'Layer ' + i);
                    button.replaceWith(group);
                    group.appendChild(button);
                }
                let n = 0;
                function advance() {
                    if(n===21)document.body.append(document.querySelector('button').cloneNode(true));
                    document.querySelector('span').setAttribute('aria-label', 'Count ' + (++n));
                }
            </script>"#;
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
        page.len()
    )
}

#[test]
fn winforms_and_edge_confirm_an_edit_and_a_separate_label() {
    let _desktop = FIXTURE_DESKTOP.lock().unwrap();
    let _form = Fixture(
        Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-STA",
                "-Command",
                r"
Add-Type -AssemblyName System.Windows.Forms
$form = New-Object Windows.Forms.Form
$form.Add_Shown({ $form.Text = 'Thalvi UIA WinForms fixture' })
$group = New-Object Windows.Forms.GroupBox
$group.Text = 'Counter'
$group.Dock = 'Fill'
$form.Controls.Add($group)
$button = New-Object Windows.Forms.Button
$button.Text = 'Advance'
$button.Top = 25
$edit = New-Object Windows.Forms.TextBox
$edit.Top = 60
$label = New-Object Windows.Forms.Label
$label.Text = 'Count 0'
$label.Top = 100
$script:n = 0
$button.Add_Click({
    $script:n++
    if ($script:n -eq 22) { $label.AccessibleName = 'Count 22' }
    else { $label.Text = 'Count ' + $script:n }
})
$group.Controls.AddRange(@($button,$edit,$label))
[Windows.Forms.Application]::Run($form)
",
            ])
            .spawn()
            .unwrap(),
    );
    exercise(
        "Thalvi UIA WinForms fixture",
        Scope::Container {
            role: Some(UIA_GroupControlTypeId.0),
            name: Some("Counter".into()),
            automation_id: None,
        },
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, shutdown) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        for incoming in listener.incoming() {
            if shutdown.try_recv().is_ok() {
                break;
            }
            let stream = incoming.unwrap();
            std::thread::spawn(move || {
                let _ = serve(stream);
            });
        }
    });
    let profile = std::env::temp_dir().join(format!("thalvi-uia-{}", std::process::id()));
    let edge = Fixture(
        Command::new(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe")
            .args([
                "--no-first-run",
                "--no-default-browser-check",
                &format!("--user-data-dir={}", profile.display()),
                &format!("--app=http://{address}/"),
            ])
            .spawn()
            .unwrap(),
    );
    exercise("Thalvi UIA Edge fixture", Scope::Document);
    stop.send(()).unwrap();
    TcpStream::connect(address).unwrap();
    server.join().unwrap();
    drop(edge);
    let _ = std::fs::remove_dir_all(profile);
}
