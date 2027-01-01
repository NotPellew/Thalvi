//! No other program gets a helper's port while a capture can still be sent to it.

use super::*;

/// Binds `port` the way a program that wants to share it or take it over would.
pub(super) fn rival(port: u16) -> io::Result<()> {
    let rival = tokio::net::TcpSocket::new_v4()?;
    rival.set_reuseaddr(true)?;
    #[cfg(unix)]
    rival.set_reuseport(true)?;
    rival.bind((Ipv4Addr::LOCALHOST, port).into())
}

#[tokio::test]
async fn no_other_program_gets_the_capture_of_a_helper_that_ends_during_it() {
    let scratch = Scratch::with_files("ended-during");
    let fake = Fake::new([Plan::default()]);
    let recognizer = recognizer(&fake, WhisperBackend::Cpu, &scratch);
    let mut session = within(recognizer.connect()).await.unwrap();
    let port = session.running.port;
    session.send_frame(&frame(1)).await.unwrap();
    assert!(rival(port).is_err(), "the port can be shared");

    // A helper gives up its port a moment before its end can be seen.
    let server = locked(&session.running.process.server).take().unwrap();
    server.abort();
    let _ = server.await;
    assert!(rival(port).is_err(), "the port can be taken");

    session.finish_audio().await.unwrap();
    let Running {
        _listener: held, ..
    } = &*session.running;
    let held = tokio::net::TcpListener::from_std(held.try_clone().unwrap()).unwrap();
    let end = async {
        let sent = held.accept().await.unwrap();
        *locked(&fake.helper(0).exit) = Some(Exit(Some(139)));
        sent
    };
    let (event, _sent) = within(async { tokio::join!(session.next_event(), end) }).await;
    let said = event.unwrap_err().to_string();
    assert!(said.contains("could not be reached"), "{said}");
}
