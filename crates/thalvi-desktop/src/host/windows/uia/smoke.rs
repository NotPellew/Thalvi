//! Exercise real `WinForms` and Chromium accessibility providers in the Windows desktop gate.

use super::*;
use crate::host::uia::{Action, Effect, Outcome, Query, Scope, connect};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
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

fn exercise(title: &str, scope: Scope) {
    let mut client = connect(|_| {}).unwrap();
    let until = Instant::now() + Duration::from_secs(30);
    let query = Query {
        scope,
        depth: 5,
        count: 64,
    };
    let (window, elements) = loop {
        assert!(Instant::now() < until, "fixture not accessible: {title}");
        if let Some(window) = Real
            .top_level_windows()
            .into_iter()
            .find(|w| Real.title(*w).contains(title))
        {
            client.prepare(window).unwrap();
            if let Ok(elements) = client.observe(window, query.clone())
                && elements.iter().any(|e| e.name == "Advance")
                && elements.iter().any(|e| e.name == "Count 0")
            {
                break (window, elements);
            }
        }
        std::thread::yield_now();
    };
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
    assert_eq!(
        client.act(
            edit.clone(),
            Action::SetValue(value.clone()),
            Effect::Value(edit, value),
            Arc::new(|| false)
        ),
        Outcome::Applied
    );
    let mut times = Vec::new();
    for n in 1..=21 {
        let start = Instant::now();
        let result = client.act(
            button.clone(),
            Action::Invoke,
            Effect::Name(label.clone(), format!("Count {n}")),
            Arc::new(|| false),
        );
        let elapsed = start.elapsed().as_micros();
        assert_eq!(result, Outcome::Applied, "{title} invocation {n}");
        if n > 1 {
            times.push(elapsed);
        }
    }
    let final_state = client.observe(window, query).unwrap();
    assert!(final_state.iter().any(|e| e.name == "Count 21"));
    assert!(
        final_state
            .iter()
            .any(|e| e.value.as_deref() == Some("fixture value"))
    );
    times.sort_unstable();
    writeln!(
        std::io::stderr(),
        "{title} warm invoke through confirmation, n=20, microseconds p50={} p95={}",
        times[9],
        times[18]
    )
    .unwrap();
}

#[test]
fn winforms_and_edge_confirm_an_edit_and_a_separate_label() {
    let _form = Fixture(
        Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-STA",
                "-Command",
                r"
Add-Type -AssemblyName System.Windows.Forms
$form = New-Object Windows.Forms.Form
$form.Text = 'Thalvi UIA WinForms fixture'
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
$button.Add_Click({ $script:n++; $label.Text = 'Count ' + $script:n })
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
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        for line in BufReader::new(&stream).lines() {
            if line.unwrap().is_empty() {
                break;
            }
        }
        let page = r#"<title>Thalvi UIA Edge fixture</title>
            <input aria-label="Entry">
            <button onclick="advance()">Advance</button>
            <span role="group" aria-label="Count 0">Counter</span>
            <script>
                let n = 0;
                function advance() {
                    document.querySelector('span').setAttribute('aria-label', 'Count ' + (++n));
                }
            </script>"#;
        write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",page.len()).unwrap();
    });
    let profile = std::env::temp_dir().join(format!("thalvi-uia-{}", std::process::id()));
    let edge = Fixture(
        Command::new(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe")
            .args([
                "--no-first-run",
                "--no-default-browser-check",
                "--force-renderer-accessibility",
                &format!("--user-data-dir={}", profile.display()),
                &format!("--app=http://{address}/"),
            ])
            .spawn()
            .unwrap(),
    );
    exercise("Thalvi UIA Edge fixture", Scope::Document);
    server.join().unwrap();
    drop(edge);
    let _ = std::fs::remove_dir_all(profile);
}
