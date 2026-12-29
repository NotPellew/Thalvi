//! Tests for the model catalog and the checksum-verified download store.

use super::*;

#[tokio::test]
async fn wake_models_report_each_catalog_head_and_whether_it_is_cached() {
    let dir = std::env::temp_dir().join(format!("thalvi-wake-models-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let store = ModelStore::in_dir(dir.clone());
    let asset = CatalogHead::HeyThalvi.asset();
    std::fs::write(
        dir.join(asset.file_name),
        vec![0; usize::try_from(asset.size).expect("size fits")],
    )
    .expect("cached head at pinned size");
    let models = store.wake_models().await;
    let cached: Vec<(&str, &str, bool, f32)> = models
        .iter()
        .map(|model| (model.name, model.title, model.cached, model.threshold))
        .collect();
    assert_eq!(
        cached,
        [
            ("hey_thalvi", "Hey Thalvi", true, 0.7),
            ("hey_mycroft", "Hey Mycroft", false, 0.5),
            ("hey_jarvis", "Hey Jarvis", false, 0.5),
        ]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// An HTTP response carrying `body` as the whole file.
fn response(body: &[u8]) -> Vec<u8> {
    let mut message = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    message.extend_from_slice(body);
    message
}

#[tokio::test]
async fn two_fetches_of_one_file_share_one_download_and_both_get_the_stored_path() {
    use std::net::Ipv4Addr;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::sync::Notify;

    const BODY: &[u8] = b"one pinned wake model";

    let dir = std::env::temp_dir().join(format!("thalvi-shared-fetch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let sha256 = hex(&Sha256::digest(BODY));
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("bind a test server");
    let url = format!(
        "http://{}/wake.onnx",
        listener.local_addr().expect("its address")
    );
    let connections = Arc::new(AtomicUsize::new(0));
    let requested = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let server = tokio::spawn({
        let connections = Arc::clone(&connections);
        let requested = Arc::clone(&requested);
        let release = Arc::clone(&release);
        async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let first = connections.fetch_add(1, Ordering::SeqCst) == 0;
                let requested = Arc::clone(&requested);
                let release = Arc::clone(&release);
                tokio::spawn(async move {
                    let mut head = [0; 1024];
                    let _ = socket.read(&mut head).await;
                    requested.notify_one();
                    if first {
                        release.notified().await;
                    }
                    let _ = socket.write_all(&response(BODY)).await;
                });
            }
        }
    });
    let fetch = |store: ModelStore| {
        let url = url.clone();
        let sha256 = sha256.clone();
        async move {
            let asset = Asset {
                kind: ModelKind::Wake,
                file_name: "wake.onnx",
                url: &url,
                size: u64::try_from(BODY.len()).expect("body size fits"),
                sha256: &sha256,
            };
            store.fetch(&asset).await
        }
    };
    let first = tokio::spawn(fetch(ModelStore::in_dir(&dir)));
    let second = tokio::spawn(fetch(ModelStore::in_dir(&dir)));
    tokio::time::timeout(Duration::from_secs(10), requested.notified())
        .await
        .expect("the first fetch asked the server for the file");
    release.notify_one();
    let path = dir.join("wake.onnx");
    for fetch in [first, second] {
        let got = tokio::time::timeout(Duration::from_secs(10), fetch)
            .await
            .expect("a fetch returned")
            .expect("the fetch ran");
        assert_eq!(got.expect("the fetch found the file"), path);
    }
    assert_eq!(connections.load(Ordering::SeqCst), 1);
    assert_eq!(std::fs::read(&path).expect("the stored file"), BODY);

    // The file gone, the next fetch downloads it again rather than waiting on anything left over.
    std::fs::remove_file(&path).expect("remove the stored file");
    let asset = Asset {
        kind: ModelKind::Wake,
        file_name: "wake.onnx",
        url: &url,
        size: u64::try_from(BODY.len()).expect("body size fits"),
        sha256: &sha256,
    };
    tokio::time::timeout(
        Duration::from_secs(10),
        ModelStore::in_dir(&dir).fetch(&asset),
    )
    .await
    .expect("the next fetch returned")
    .expect("the next fetch downloaded the file");
    assert_eq!(connections.load(Ordering::SeqCst), 2);
    assert_eq!(std::fs::read(&path).expect("the stored file"), BODY);

    server.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Waits until a second fetch of `path` has subscribed to the attempt in flight.
async fn follower_joined(path: &Path) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let joined = FETCHING
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(path)
                .is_some_and(|in_flight| in_flight.outcome.receiver_count() > 0);
            if joined {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the second fetch joined the download in flight");
}

/// Waits until the download of `path` in flight has received `bytes`.
async fn leader_received(path: &Path, bytes: u64) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let received = FETCHING
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(path)
                .is_some_and(|in_flight| *in_flight.progress.borrow() == bytes);
            if received {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the leading fetch received the first part");
}

/// Fetches the wake file of `size` bytes from `url` into `store`, with the byte counts it was told.
async fn fetch_counting(
    store: ModelStore,
    url: String,
    sha256: String,
    size: usize,
) -> (Result<PathBuf, ModelError>, Vec<u64>) {
    let asset = Asset {
        kind: ModelKind::Wake,
        file_name: "wake.onnx",
        url: &url,
        size: u64::try_from(size).expect("body size fits"),
        sha256: &sha256,
    };
    let mut told = Vec::new();
    let result = store
        .fetch_reporting(&asset, |bytes| told.push(bytes))
        .await;
    (result, told)
}

#[tokio::test]
async fn two_fetches_of_one_corrupt_file_share_one_download_and_a_later_retry_fetches_again() {
    use std::net::Ipv4Addr;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::sync::Notify;

    const GOOD: &[u8] = b"one pinned wake model";
    const CORRUPT: &[u8] = b"one pinned wake modeX";

    let dir = std::env::temp_dir().join(format!(
        "thalvi-shared-corrupt-fetch-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let sha256 = hex(&Sha256::digest(GOOD));
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("bind a test server");
    let url = format!(
        "http://{}/wake.onnx",
        listener.local_addr().expect("its address")
    );
    let connections = Arc::new(AtomicUsize::new(0));
    let requested = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let server = tokio::spawn({
        let connections = Arc::clone(&connections);
        let requested = Arc::clone(&requested);
        let release = Arc::clone(&release);
        async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let first = connections.fetch_add(1, Ordering::SeqCst) == 0;
                let requested = Arc::clone(&requested);
                let release = Arc::clone(&release);
                tokio::spawn(async move {
                    let mut head = [0; 1024];
                    let _ = socket.read(&mut head).await;
                    requested.notify_one();
                    let reply = response(CORRUPT);
                    let (part, rest) = reply.split_at(reply.len() - CORRUPT.len() / 2);
                    let _ = socket.write_all(part).await;
                    if first {
                        release.notified().await;
                    }
                    let _ = socket.write_all(rest).await;
                });
            }
        }
    });
    let fetch = |store| fetch_counting(store, url.clone(), sha256.clone(), GOOD.len());
    let first = tokio::spawn(fetch(ModelStore::in_dir(&dir)));
    tokio::time::timeout(Duration::from_secs(10), requested.notified())
        .await
        .expect("the first fetch asked the server for the file");
    let path = dir.join("wake.onnx");
    let part = (CORRUPT.len() - CORRUPT.len() / 2) as u64;
    leader_received(&path, part).await;
    let second = tokio::spawn(fetch(ModelStore::in_dir(&dir)));
    follower_joined(&path).await;
    release.notify_one();
    let (second, told) = tokio::time::timeout(Duration::from_secs(10), second)
        .await
        .expect("the second fetch returned")
        .expect("the fetch ran");
    assert_eq!(
        told.first(),
        Some(&part),
        "a fetch that joins is told at once how far the download is"
    );
    let (first, _) = tokio::time::timeout(Duration::from_secs(10), first)
        .await
        .expect("the first fetch returned")
        .expect("the fetch ran");
    for result in [first, second] {
        let err = result.expect_err("corrupt file fails checksum");
        assert!(matches!(err, ModelError::Checksum { .. }), "{err}");
    }
    assert_eq!(
        connections.load(Ordering::SeqCst),
        2,
        "both fetches share one download and its one retry"
    );
    assert!(!path.exists());

    // An explicit retry after the failure starts a fresh attempt.
    let err = tokio::time::timeout(Duration::from_secs(10), fetch(ModelStore::in_dir(&dir)))
        .await
        .expect("retry returned")
        .0
        .expect_err("corrupt retry fails checksum");
    assert!(matches!(err, ModelError::Checksum { .. }), "{err}");
    assert_eq!(connections.load(Ordering::SeqCst), 4);

    server.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn cancelling_the_leading_fetch_lets_a_waiting_follower_finish() {
    use std::net::Ipv4Addr;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::sync::Notify;

    const BODY: &[u8] = b"recovered wake model";

    let dir = std::env::temp_dir().join(format!(
        "thalvi-cancel-handoff-fetch-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let sha256 = hex(&Sha256::digest(BODY));
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("bind a test server");
    let url = format!(
        "http://{}/wake.onnx",
        listener.local_addr().expect("its address")
    );
    let connections = Arc::new(AtomicUsize::new(0));
    let first_started = Arc::new(Notify::new());
    let server = tokio::spawn({
        let connections = Arc::clone(&connections);
        let first_started = Arc::clone(&first_started);
        async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let first = connections.fetch_add(1, Ordering::SeqCst) == 0;
                let first_started = Arc::clone(&first_started);
                tokio::spawn(async move {
                    let mut head = [0; 1024];
                    let _ = socket.read(&mut head).await;
                    if first {
                        first_started.notify_one();
                        std::future::pending::<()>().await;
                    } else {
                        let _ = socket.write_all(&response(BODY)).await;
                    }
                });
            }
        }
    });
    let fetch = |store: ModelStore| {
        let url = url.clone();
        let sha256 = sha256.clone();
        async move {
            let asset = Asset {
                kind: ModelKind::Wake,
                file_name: "wake.onnx",
                url: &url,
                size: u64::try_from(BODY.len()).expect("body size fits"),
                sha256: &sha256,
            };
            store.fetch(&asset).await
        }
    };
    let leader = tokio::spawn(fetch(ModelStore::in_dir(&dir)));
    tokio::time::timeout(Duration::from_secs(10), first_started.notified())
        .await
        .expect("leader requested file");
    let follower = tokio::spawn(fetch_counting(
        ModelStore::in_dir(&dir),
        url.clone(),
        sha256.clone(),
        BODY.len(),
    ));
    let path = dir.join("wake.onnx");
    follower_joined(&path).await;

    leader.abort();
    assert!(leader.await.expect_err("leader aborted").is_cancelled());
    let (got, told) = tokio::time::timeout(Duration::from_secs(10), follower)
        .await
        .expect("follower completed")
        .expect("follower ran");
    assert_eq!(got.expect("follower downloaded the file"), path);
    assert!(
        !told.contains(&0) && told.last() == Some(&(BODY.len() as u64)),
        "a fetch that joined before any byte arrived is told only of bytes that did: {told:?}"
    );
    assert_eq!(connections.load(Ordering::SeqCst), 2);
    assert_eq!(std::fs::read(&path).expect("saved"), BODY);

    server.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stale_partial_files_are_removed_and_a_running_processs_file_stays() {
    let dir = std::env::temp_dir().join(format!("thalvi-stale-parts-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("runtimes")).expect("temp dir");
    std::fs::create_dir_all(dir.join("unified_160ms.gpu")).expect("temp dir");

    // A partial file from a process that no longer runs.
    let dead = dir.join("model.99999999-0.part");
    std::fs::write(&dead, b"partial").expect("dead partial file");
    // A partial file from this running process.
    let live = dir.join(format!("model.{}-0.part", std::process::id()));
    std::fs::write(&live, b"partial").expect("live partial file");
    // A complete model file and a file that is not a partial download.
    let complete = dir.join("model.onnx");
    std::fs::write(&complete, b"complete").expect("complete model");
    let other = dir.join("notes.txt");
    std::fs::write(&other, b"notes").expect("unrelated file");
    // A partial chat runtime archive from a dead process in the runtimes subfolder.
    let dead_runtime = dir.join("runtimes/llama.tar.99999999-1.part");
    std::fs::write(&dead_runtime, b"partial").expect("dead runtime partial file");
    // A partial chat runtime archive from this running process.
    let live_runtime = dir.join(format!("runtimes/llama.tar.{}-1.part", std::process::id()));
    std::fs::write(&live_runtime, b"partial").expect("live runtime partial file");
    // A partial GPU model file from a dead process in the GPU subfolder.
    let dead_gpu = dir.join("unified_160ms.gpu/encoder.fp16.99999999-2.part");
    std::fs::write(&dead_gpu, b"partial").expect("dead GPU partial file");
    // A partial GPU model file from this running process.
    let live_gpu = dir.join(format!(
        "unified_160ms.gpu/encoder.fp16.{}-2.part",
        std::process::id()
    ));
    std::fs::write(&live_gpu, b"partial").expect("live GPU partial file");
    // A complete GPU model file and a file that is not a partial download.
    let complete_gpu = dir.join("unified_160ms.gpu/encoder.fp16.onnx");
    std::fs::write(&complete_gpu, b"complete").expect("complete GPU model");
    let other_gpu = dir.join("unified_160ms.gpu/notes.txt");
    std::fs::write(&other_gpu, b"notes").expect("unrelated GPU file");

    ModelStore::in_dir(&dir).cleanup_stale_parts();

    assert!(!dead.exists(), "a dead process's partial file is removed");
    assert!(live.exists(), "a running process's partial file stays");
    assert!(complete.exists(), "a complete model file stays");
    assert!(other.exists(), "an unrelated file stays");
    assert!(
        !dead_runtime.exists(),
        "a dead process's runtime partial file is removed"
    );
    assert!(
        live_runtime.exists(),
        "a running process's runtime partial file stays"
    );
    assert!(
        !dead_gpu.exists(),
        "a dead process's GPU partial file is removed"
    );
    assert!(
        live_gpu.exists(),
        "a running process's GPU partial file stays"
    );
    assert!(complete_gpu.exists(), "a complete GPU model file stays");
    assert!(other_gpu.exists(), "an unrelated GPU file stays");

    let _ = std::fs::remove_dir_all(&dir);
}
