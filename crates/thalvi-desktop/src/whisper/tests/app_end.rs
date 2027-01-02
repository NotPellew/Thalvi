//! The processes Thalvi starts for its local models end when Thalvi is killed, on every system.

use std::any::Any;
use std::io::Read;

use super::*;
use crate::chat::{Launch as _, Line, Spawn};

const APP: &str = "THALVI_WHISPER_KILLED_APP";

/// The test runs itself as an app that starts one helper, then kills that app, which runs no
/// destructor. The helper would keep its connection open for longer than the test waits.
#[tokio::test]
async fn a_helper_does_not_outlive_an_app_that_is_killed() {
    if let Ok(helper) = std::env::var(APP) {
        let address = std::env::var("THALVI_WHISPER_TEST_CHILD").unwrap();
        let _running: Box<dyn Any> = match helper.as_str() {
            "whisper" => Box::new(spawn_helper(&mut helper_command(&address)).unwrap()),
            "chat" => {
                let program = std::env::current_exe().unwrap();
                Box::new(
                    Spawn
                        .launch(
                            &program,
                            &HELPER_FIXTURE.map(OsString::from),
                            &Line::at_port(0).unwrap(),
                        )
                        .unwrap(),
                )
            }
            other => panic!("no helper is called {other}"),
        };
        let _ = std::io::stdin().read(&mut [0]);
        return;
    }
    for helper in ["whisper", "chat"] {
        let listener = within(tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)))
            .await
            .unwrap();
        let mut app = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "whisper::tests::app_end::a_helper_does_not_outlive_an_app_that_is_killed",
            ])
            .env(APP, helper)
            .env(
                "THALVI_WHISPER_TEST_CHILD",
                listener.local_addr().unwrap().to_string(),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let (mut stream, _) = within(listener.accept()).await.unwrap();
        within(stream.read_u32_le()).await.unwrap();
        within(app.kill()).await.unwrap();
        let ended = tokio::time::timeout(WAIT, stream.read(&mut [0])).await;
        assert!(ended.is_ok(), "the {helper} helper outlived the app");
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_helper_is_killed_when_the_thread_that_started_it_ends() {
    use std::os::unix::process::ExitStatusExt;

    let listener = within(tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let mut child =
        std::thread::spawn(move || spawn_helper(&mut helper_command(&address)).unwrap())
            .join()
            .unwrap();
    let ended = tokio::time::timeout(WAIT, async {
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    if ended.is_err() {
        child.kill().unwrap();
    }
    let status = ended.expect("the helper ended with the thread that started it");
    assert_eq!(status.signal(), Some(9), "SIGKILL, not {status}");
}
