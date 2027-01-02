//! The clients that words are sent with: one for the servers named in Settings, one for each helper on this computer.

use std::io;

use reqwest::redirect::Policy;
use reqwest::{ClientBuilder, RequestBuilder};

/// Whether `to` is on the server that answered for `from`: the same host and port, or its `https`
/// side. [`reqwest::Url::port`] is `None` for a scheme's own port, so 80 to 443 counts as the same.
fn same_server(from: &reqwest::Url, to: &reqwest::Url) -> bool {
    from.host() == to.host()
        && from.port() == to.port()
        && (from.scheme() == to.scheme() || to.scheme() == "https")
}

/// Sends captures and words to the servers named in Settings. It follows a redirect only on the same
/// server; any other redirect is the answer, and fails by its status.
#[derive(Clone, Debug)]
pub struct ProviderClient(reqwest::Client);

impl ProviderClient {
    /// # Errors
    /// The system's TLS or resolver setup could not be loaded.
    #[expect(clippy::disallowed_methods, reason = "this is the client to use")]
    pub fn new() -> reqwest::Result<Self> {
        let policy = Policy::custom(|attempt| {
            let stays = attempt
                .previous()
                .last()
                .is_some_and(|from| same_server(from, attempt.url()));
            if stays {
                Policy::default().redirect(attempt)
            } else {
                attempt.stop()
            }
        });
        reqwest::Client::builder()
            .redirect(policy)
            .build()
            .map(Self)
    }

    pub(crate) fn post(&self, url: &str) -> RequestBuilder {
        self.0.post(url)
    }
}

/// Reaches one helper on this computer and nothing else: it ignores any proxy a user set and
/// follows no redirect.
#[derive(Clone, Debug)]
pub struct HelperClient {
    client: reqwest::Client,
    /// The URL before any path.
    origin: String,
}

impl HelperClient {
    /// The helper on a loopback port.
    ///
    /// # Errors
    /// Why no client could be made.
    pub(crate) fn at_port(port: u16) -> io::Result<Self> {
        Self::new(format!("http://127.0.0.1:{port}"), |client| client)
    }

    /// The helper at `origin`, which `connect` says how to reach.
    ///
    /// # Errors
    /// Why no client could be made.
    #[expect(clippy::disallowed_methods, reason = "this is the client to use")]
    pub(crate) fn new(
        origin: String,
        connect: impl FnOnce(ClientBuilder) -> ClientBuilder,
    ) -> io::Result<Self> {
        let client = connect(reqwest::Client::builder())
            .no_proxy()
            .redirect(Policy::none())
            .build()
            .map_err(io::Error::other)?;
        Ok(Self { client, origin })
    }

    pub(crate) fn get(&self, path: &str) -> RequestBuilder {
        self.client.get(format!("{}{path}", self.origin))
    }

    pub(crate) fn post(&self, path: &str) -> RequestBuilder {
        self.client.post(format!("{}{path}", self.origin))
    }
}

#[cfg(test)]
mod tests {
    use super::{HelperClient, same_server};

    #[test]
    fn a_redirect_stays_only_on_the_same_host_and_port_and_never_leaves_https() {
        let rows = [
            ("http://nas:8000/v1/a", "http://nas:8000/b", true),
            ("https://nas/v1/a", "https://NAS:443/v1/a/", true),
            ("http://nas/v1/a", "https://nas/v1/a", true),
            ("http://nas:8000/v1/a", "https://nas:8000/v1/a", true),
            ("https://nas/v1/a", "http://nas/v1/a", false),
            ("https://nas:8000/v1/a", "http://nas:8000/v1/a", false),
            ("http://nas:8000/v1/a", "http://nas:9000/v1/a", false),
            ("http://nas:8000/v1/a", "https://nas/v1/a", false),
            ("https://api.example/v1/a", "https://example/v1/a", false),
            ("https://api.example/v1/a", "https://127.0.0.1/v1/a", false),
            ("http://localhost:8000/a", "http://127.0.0.1:8000/a", false),
        ];
        for (from, to, stays) in rows {
            let url = |text| reqwest::Url::parse(text).expect("a URL");
            assert_eq!(same_server(&url(from), &url(to)), stays, "{from} to {to}");
        }
    }

    #[tokio::test]
    async fn a_redirect_takes_nothing_from_a_helper_to_another_port() {
        let other = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let moved = format!("http://{}/", other.local_addr().unwrap());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = HelperClient::at_port(listener.local_addr().unwrap().port()).unwrap();
        let helper = axum::Router::new()
            .fallback(move || async move { axum::response::Redirect::temporary(&moved) });
        let helper = tokio::spawn(async { axum::serve(listener, helper).await });
        let asked = client.post("/inference").body("the words").send();
        tokio::select! {
            answer = asked => assert_eq!(answer.unwrap().status(), 307),
            _ = other.accept() => panic!("the other port was asked"),
        }
        helper.abort();
    }
}
