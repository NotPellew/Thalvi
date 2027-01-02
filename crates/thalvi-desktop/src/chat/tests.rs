//! Tests for the local chat server: its arguments and lifecycle.

use std::cell::{Cell, RefCell};

use super::fakes::{FakeLaunch, LaunchControl};
use super::*;

const GGUF: Asset<'static> = Asset {
    kind: ModelKind::ChatModel,
    file_name: "test.gguf",
    url: "http://127.0.0.1:9/test.gguf",
    size: 4,
    sha256: "00",
};
const FILES: Files<'static> = Files {
    runtime: CPU_ARCHIVE,
    folder: "runtimes/test",
    model: GGUF,
};

fn installed(test: &str) -> (PathBuf, ModelStore) {
    let dir = std::env::temp_dir().join(format!("thalvi-chat-{test}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("runtimes/test/llama")).expect("folder");
    std::fs::write(dir.join("runtimes/test/llama/llama-server"), "x").expect("server");
    std::fs::write(dir.join("test.gguf"), "gguf").expect("model");
    (dir.clone(), ModelStore::in_dir(dir))
}

fn chat(test: &str) -> (Chat, LaunchControl, PathBuf) {
    let (dir, store) = installed(test);
    let (launch, control) = FakeLaunch::new();
    (
        Chat::new(store, Build::Cpu, FILES, Box::new(launch)),
        control,
        dir,
    )
}

/// Starts the server for one use and says how it ended: the endpoint's key, or the error.
async fn use_it(chat: &mut Chat) -> (Result<String, WritingError>, Vec<bool>) {
    let told = RefCell::new(Vec::new());
    let result = chat.ready(|again| told.borrow_mut().push(again)).await;
    (
        result
            .map(|ready| match ready.server {
                WritingServer::Helper { key, .. } => key.value().to_owned(),
                WritingServer::Provider(..) => panic!("not the helper"),
            })
            .map_err(|f| f.error),
        told.into_inner(),
    )
}

#[tokio::test(start_paused = true)]
async fn the_server_listens_only_where_it_is_told_behind_a_fresh_key_with_thinking_off() {
    let (mut chat, control, dir) = chat("args");
    let first = use_it(&mut chat).await.0.expect("starts");
    let spawned = control.spawned(0);
    let model = dir.join("test.gguf").to_string_lossy().into_owned();
    assert_eq!(
        spawned.args,
        [
            "--host",
            "127.0.0.1",
            "--port",
            "40000",
            "--api-key",
            &first,
            "--reasoning-budget",
            "0",
            "--temp",
            "0",
            "--jinja",
            "--chat-template-kwargs",
            r#"{"enable_thinking":false}"#,
            "--ctx-size",
            "2048",
            "--parallel",
            "1",
            "--threads",
            &std::thread::available_parallelism()
                .map_or(4, |n| n.get().min(8))
                .to_string(),
            "--gpu-layers",
            "0",
            "-m",
            &model,
        ]
    );
    assert_eq!(first.len(), 64, "256 bits of key");

    control.exit(0);
    let second = use_it(&mut chat).await.0.expect("starts again");
    assert_ne!(first, second, "every start has its own key");
    assert_eq!(control.spawns(), 2);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(start_paused = true)]
async fn a_ready_server_is_used_again_and_dropping_the_chat_kills_it() {
    let (mut chat, control, dir) = chat("kill");
    let (first, told) = use_it(&mut chat).await;
    let (second, told_again) = use_it(&mut chat).await;
    assert_eq!(first, second, "the same server answers both uses");
    assert_eq!(
        (told, told_again),
        (vec![false], vec![]),
        "only a start is told"
    );
    assert_eq!(control.spawns(), 1);
    assert!(!control.killed(0));
    drop(chat);
    assert!(control.killed(0), "the child is killed with the engine");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(start_paused = true)]
async fn a_server_that_ended_is_started_once_more_on_the_next_use_and_no_more_if_that_fails() {
    for restart_fails in [false, true] {
        let (mut chat, control, dir) = chat(if restart_fails { "twice" } else { "crash" });
        use_it(&mut chat).await.0.expect("first start");
        control.exit(0);
        if restart_fails {
            control.dead_from_now();
        }
        let (second, told) = use_it(&mut chat).await;
        assert_eq!(told, [true], "told it is a start again");
        assert_eq!(control.spawns(), 2, "no third start in that use");
        if restart_fails {
            assert_eq!(second, Err(WritingError::Stopped));
            assert_eq!(use_it(&mut chat).await.0, Err(WritingError::Stopped));
            assert_eq!(
                control.spawns(),
                2,
                "later uses cannot start a third process"
            );
        } else {
            assert!(second.is_ok(), "{second:?}");
            assert!(control.killed(0), "the ended one is let go");
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[tokio::test(start_paused = true)]
async fn the_first_start_failing_is_a_start_failure_and_the_next_use_tries_again() {
    let (mut chat, control, dir) = chat("first");
    control.refuse_to_launch(true);
    let (first, _) = use_it(&mut chat).await;
    assert_eq!(first, Err(WritingError::StartFailed));
    assert_eq!(control.spawns(), 0);
    control.refuse_to_launch(false);
    let (second, told) = use_it(&mut chat).await;
    assert!(second.is_ok(), "{second:?}");
    assert_eq!(told, [true]);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(start_paused = true)]
async fn a_use_before_the_files_are_there_starts_nothing() {
    let (mut chat, control, dir) = chat("missing");
    std::fs::remove_file(dir.join("test.gguf")).expect("remove");
    assert_eq!(use_it(&mut chat).await.0, Err(WritingError::NotInstalled));
    std::fs::write(dir.join("test.gguf"), "gguf").expect("model");
    std::fs::remove_dir_all(dir.join("runtimes")).expect("remove");
    assert_eq!(use_it(&mut chat).await.0, Err(WritingError::NotInstalled));
    assert_eq!(control.spawns(), 0);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(start_paused = true)]
async fn a_server_still_loading_is_waited_for_and_a_dropped_wait_leaves_it_loading() {
    let (mut chat, control, dir) = chat("loading");
    control.loading_from_now();
    let told = Cell::new(0);
    let waited = tokio::time::timeout(
        Duration::from_secs(5),
        chat.ready(|_| told.set(told.get() + 1)),
    )
    .await;
    assert!(waited.is_err(), "still loading after five seconds");
    control.healthy(0);
    let (result, again) = use_it(&mut chat).await;
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(again, [false], "the same start, not a start again");
    assert_eq!(control.spawns(), 1);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn an_archive_is_accepted_with_exactly_one_server_and_nothing_outside_its_folder() {
    let cases: [(&[&str], Result<(), &str>); 9] = [
        (
            &[
                "llama-b12255/",
                "llama-b12255/llama-server",
                "llama-b12255/libllama.so",
            ],
            Ok(()),
        ),
        (&["llama-server.exe", "ggml.dll"], Ok(())),
        (&["a/llama-server/", "a/llama-server"], Ok(())),
        (&["../llama-server"], Err("outside its folder")),
        (&["a/../../llama-server"], Err("outside its folder")),
        (&["/usr/bin/llama-server"], Err("outside its folder")),
        (
            &["C:\\Windows\\llama-server.exe"],
            Err("outside its folder"),
        ),
        (
            &["a/llama-server", "b/llama-server.exe"],
            Err("more than one"),
        ),
        (&["a/libllama.so"], Err("no llama-server")),
    ];
    for (members, expected) in cases {
        let result = check_members(members);
        match expected {
            Ok(()) => assert_eq!(result, Ok(()), "{members:?}"),
            Err(why) => assert!(
                result.as_ref().is_err_and(|reason| reason.contains(why)),
                "{members:?}: {result:?}"
            ),
        }
    }
}

/// Stands in for the Vulkan `llama-server`: leaves a mark when run, then prints `listing`.
#[cfg(unix)]
fn vulkan_server(dir: &Path, listing: &str, exit: u8) -> PathBuf {
    let folder = dir.join(Build::Vulkan.files().folder);
    std::fs::create_dir_all(&folder).expect("folder");
    let server = folder.join("llama-server");
    let script = format!("#!/bin/sh\ntouch \"$0.ran\"\ncat <<'EOF'\n{listing}\nEOF\nexit {exit}\n");
    write_program(&server, &script);
    server
}

#[cfg(unix)]
fn write_program(path: &Path, script: &str) {
    use std::os::unix::fs::PermissionsExt;
    // A child writes the script so concurrent test launches cannot inherit a writable fd.
    let status = Command::new("/bin/sh")
        .arg("-c")
        .arg(r#"set -C; printf '%s' "$1" > "$2""#)
        .arg("sh")
        .arg(script)
        .arg(path)
        .status()
        .expect("writer");
    assert!(status.success(), "writer: {status}");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("mode");
}

#[cfg(unix)]
#[tokio::test]
async fn every_server_listens_in_its_own_folder_that_no_other_user_can_enter() {
    use std::os::unix::fs::PermissionsExt;
    const SOCKET: &str = "THALVI_CHAT_TEST_SOCKET";
    if let Some(socket) = std::env::var_os(SOCKET) {
        let listener = tokio::net::UnixListener::bind(socket).expect("free address");
        let answer = axum::Router::new().fallback(|| async { "the server" });
        axum::serve(listener, answer).await.expect("serves");
    }
    let (dir, store) = installed("socket");
    let server = dir.join("runtimes/test/llama/llama-server");
    std::fs::remove_file(&server).expect("placeholder");
    let script = format!(
        "#!/bin/sh\nprintf %s \"$2\" > \"$0.host\"\n{SOCKET}=\"$2\" exec '{}' --exact \
         chat::tests::every_server_listens_in_its_own_folder_that_no_other_user_can_enter\n",
        std::env::current_exe().expect("test program").display()
    );
    write_program(&server, &script);
    let mut chat = Chat::new(store, Build::Cpu, FILES, Box::new(Spawn));
    let mut folders = Vec::new();
    for _ in 0..2 {
        let ready = chat.ready(|_| ()).await.expect("starts");
        let WritingServer::Helper { client, .. } = ready.server else {
            panic!("not the helper");
        };
        let answer = client.get("/models").send().await.expect("answers");
        let answer = crate::secondary::answer::read(answer).await;
        assert_eq!(answer.as_deref(), Some(&b"the server"[..]));

        let host = std::fs::read_to_string(dir.join("runtimes/test/llama/llama-server.host"));
        let folder = PathBuf::from(host.expect("host"));
        let folder = folder.parent().expect("a folder").to_owned();
        let mode = std::fs::metadata(&folder).expect("folder").permissions();
        assert_eq!(mode.mode() & 0o777, 0o700, "{}", folder.display());
        assert!(!folders.contains(&folder), "an address is used once");
        folders.push(folder);
        assert!(chat.stop(&crate::metrics::Recorder::disabled().metrics()));
    }
    for folder in folders {
        assert!(!folder.exists(), "{} was left behind", folder.display());
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(windows)]
#[tokio::test]
async fn words_reach_only_the_server_that_was_started_and_pass_by_any_proxy() {
    use tokio::io::AsyncReadExt;
    const NAME: &str =
        "chat::tests::words_reach_only_the_server_that_was_started_and_pass_by_any_proxy";
    const ADDRESS: &str = "THALVI_CHAT_TEST_ADDRESS";
    const PROXIED: &str = "THALVI_CHAT_TEST_PROXIED";
    if let Ok(address) = std::env::var(ADDRESS) {
        let listener = tokio::net::TcpListener::bind(address).await.expect("bind");
        let answer = axum::Router::new().fallback(|| async { "the server" });
        axum::serve(listener, answer).await.expect("serves");
    }
    if std::env::var_os(PROXIED).is_none() {
        // A proxy setting holds for the whole process, so only a child gets one. Nothing answers it.
        let child = tokio::process::Command::new(std::env::current_exe().expect("test program"))
            .args(["--exact", NAME])
            .env(PROXIED, "1")
            .env("HTTP_PROXY", "http://127.0.0.1:9")
            .env("ALL_PROXY", "http://127.0.0.1:9")
            .env_remove("NO_PROXY")
            .output()
            .await
            .expect("runs");
        let printed = String::from_utf8_lossy(&child.stdout);
        assert!(
            child.status.success() && printed.contains("1 passed"),
            "{printed}"
        );
        return;
    }
    let start = |line: &Line| {
        let mut command = Command::new(std::env::current_exe().expect("test program"));
        command
            .args(["--exact", NAME])
            .env(ADDRESS, line.origin.trim_start_matches("http://"))
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        Child::start(&mut command, line).expect("starts")
    };
    let words = |server: &Child| {
        server
            .client()
            .post("/")
            .body("made-up words")
            .timeout(Duration::from_secs(2))
            .send()
    };

    let own = line().expect("a port");
    let server = start(&own);
    tokio::time::timeout(Duration::from_secs(20), async {
        while !server.healthy().await {
            tokio::time::sleep(POLL).await;
        }
    })
    .await
    .expect("its own server answers");
    let answer = words(&server).await.expect("answers");
    let answer = crate::secondary::answer::read(answer).await;
    assert_eq!(answer.as_deref(), Some(&b"the server"[..]));

    let taken = line().expect("a port");
    let mut server = start(&taken);
    server.process.kill().expect("killed");
    server.process.wait().expect("ended");
    let rival = tokio::net::TcpListener::bind(taken.origin.trim_start_matches("http://"))
        .await
        .expect("the port is free");
    assert!(!server.healthy().await);
    assert!(words(&server).await.is_err());
    for request in ["health", "words"] {
        let mut got = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), async {
            let (mut connection, _) = rival.accept().await.expect("accepts");
            // A connection closed without a goodbye is an error here; what came before it is kept.
            let _ = connection.read_to_end(&mut got).await;
        })
        .await
        .expect(request);
        assert_eq!(String::from_utf8_lossy(&got), "", "{request}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn the_runtime_follows_the_vulkan_device_check_unless_the_cpu_was_asked_for() {
    const GPU: &str = "Available devices:\n  Vulkan0: AMD Radeon 8060S (65536 MiB)";
    const NO_GPU: &str = "Available devices:\n  CPU: llvmpipe (0 MiB)";
    // (name, what the server prints and exits with, or none installed, requested, build, ran)
    let cases = [
        ("a Vulkan device", Some((GPU, 0)), None, Build::Vulkan, true),
        (
            "a Vulkan device as asked",
            Some((GPU, 0)),
            Some(Build::Vulkan),
            Build::Vulkan,
            true,
        ),
        (
            "a Vulkan device but the CPU asked for",
            Some((GPU, 0)),
            Some(Build::Cpu),
            Build::Cpu,
            false,
        ),
        (
            "no Vulkan device",
            Some((NO_GPU, 0)),
            None,
            Build::Cpu,
            true,
        ),
        (
            "a device check that fails",
            Some((GPU, 1)),
            None,
            Build::Cpu,
            true,
        ),
        (
            "no Vulkan runtime installed",
            None,
            Some(Build::Vulkan),
            Build::Cpu,
            false,
        ),
    ];
    for (name, server, requested, expected, ran) in cases {
        let (dir, store) = installed("device");
        let marker = server.map(|(listing, exit)| {
            let mut path = vulkan_server(&dir, listing, exit).into_os_string();
            path.push(".ran");
            PathBuf::from(path)
        });
        assert_eq!(Build::installed(&store, requested), expected, "{name}");
        assert_eq!(
            marker.is_some_and(|marker| marker.exists()),
            ran,
            "{name}: whether the device check ran"
        );
        let mut chat = Chat::on_computer(store, requested);
        let _ = chat.ready(|_| {}).await;
        assert_eq!(chat.build(), expected, "{name}: the first use picks it");
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[test]
fn each_build_has_its_own_pinned_files() {
    let (cpu, vulkan) = (Build::Cpu.files(), Build::Vulkan.files());
    assert_ne!(cpu.folder, vulkan.folder);
    assert_ne!(cpu.runtime.sha256, vulkan.runtime.sha256);
    assert_eq!(cpu.model.file_name, vulkan.model.file_name);
    for files in [cpu, vulkan] {
        assert!(
            files
                .runtime
                .url
                .starts_with("https://github.com/ggml-org/llama.cpp/releases/download/b12255/")
        );
        assert_eq!(files.runtime.sha256.len(), 64);
    }
}
