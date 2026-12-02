//! The one place every source client (GitHub, Wago.io, TukUI, WoWInterface)
//! is configured, so none of them can wait forever on a stalled server.

use std::time::Duration;

use lemonup_core::SourceKind;
use reqwest::header::{HeaderMap, HeaderValue, LOCATION, RETRY_AFTER};
use reqwest::{ClientBuilder, Response, StatusCode, Url};
use time::OffsetDateTime;

use crate::source_error::{SourceError, SourceErrorKind};

/// How long to wait for a connection to be established.
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long to wait for the next chunk of data. This is per read, not a total
/// deadline, so a large download still works as long as bytes keep flowing.
pub(crate) const READ_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) fn client_builder() -> ClientBuilder {
    client_builder_with(CONNECT_TIMEOUT, READ_TIMEOUT)
}

/// `value` with `https://` in front when it is a link to `site`, or to a part of it such as
/// `www.` or `addons.`, typed or pasted without one: `github.com/owner/repo`. Anything else
/// comes back as it is. A link without a scheme is always read as https, never http.
///
/// The host is the one `Url` reads from the link, so a text that only starts like the site
/// (`github.com@example.com`, or another site with the name later in its path) gets nothing.
pub(crate) fn with_https<'a>(value: &'a str, site: &str) -> std::borrow::Cow<'a, str> {
    let trimmed = value.trim();
    // A scheme, like a port, has its colon before the first slash.
    let front = trimmed
        .split(['/', '\\', '?', '#'])
        .next()
        .unwrap_or_default();
    if front.is_empty() || front.contains(':') {
        return value.into();
    }
    let link = format!("https://{trimmed}");
    let on_site = Url::parse(&link).is_ok_and(|url| {
        url.username().is_empty()
            && url.password().is_none()
            && url.host_str().is_some_and(|host| host_is(host, site))
    });
    if on_site { link.into() } else { value.into() }
}

/// Whether `host` is `site` or a part of it, such as `www.` or `addons.`. A name that only
/// ends like the site (`notgithub.com`) is another site.
pub(crate) fn host_is(host: &str, site: &str) -> bool {
    host == site
        || host
            .strip_suffix(site)
            .is_some_and(|part| part.len() > 1 && part.ends_with('.'))
}

fn client_builder_with(connect: Duration, read: Duration) -> ClientBuilder {
    reqwest::Client::builder()
        .user_agent("LemonUp/2 (+https://github.com/archcorsair/lemonup)")
        .connect_timeout(connect)
        .read_timeout(read)
        .redirect(redirect_policy())
}

/// Follows redirects as reqwest does on its own, as many as it does, except one that would
/// leave https. That one is handed back as it is and never fetched: a download goes through
/// `follow_download_redirects`, which reports it, and any other request fails to read the
/// redirect page as its answer.
fn redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        let allowed = attempt
            .previous()
            .last()
            .is_none_or(|current| redirect_allowed(current, attempt.url()));
        if attempt.previous().len() > MAX_FOLLOWED_REDIRECTS {
            attempt.error("too many redirects")
        } else if allowed {
            attempt.follow()
        } else {
            attempt.stop()
        }
    })
}

/// Whether a redirect from `current` may go to `next`: to https always, to http only from
/// http (a server on this computer in a test), and to nothing else.
fn redirect_allowed(current: &Url, next: &Url) -> bool {
    match next.scheme() {
        "https" => true,
        "http" => current.scheme() == "http",
        _ => false,
    }
}

/// `response` when its status is a success, else the error `map_error` makes of it. A source
/// that asks LemonUp to slow down (429) gives a `SlowDown` with the time its `Retry-After`
/// names, if any, and `source` is paused until then.
pub(crate) fn ensure_success(
    response: Response,
    source: SourceKind,
    map_error: fn(reqwest::Error) -> SourceError,
) -> Result<Response, SourceError> {
    let retry_at = retry_after(response.headers(), OffsetDateTime::now_utc());
    let mut error = match response.error_for_status() {
        Ok(response) => return Ok(response),
        Err(error) => map_error(error),
    };
    if error.kind == SourceErrorKind::SlowDown {
        error.retry_at = retry_at;
        crate::source_pause::note(source, &error);
    }
    Err(error)
}

/// The time a `Retry-After` header names: a number of seconds from `now`, or an HTTP date.
fn retry_after(headers: &HeaderMap, now: OffsetDateTime) -> Option<OffsetDateTime> {
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(seconds) = value.parse::<u32>() {
        return Some(now + time::Duration::seconds(i64::from(seconds)));
    }
    OffsetDateTime::parse(value, &time::format_description::well_known::Rfc2822).ok()
}

/// How many redirects `follow_download_redirects` follows itself, as many as reqwest does.
const MAX_FOLLOWED_REDIRECTS: usize = 10;

/// The download `response` once every redirect is followed, so a redirect page is never taken
/// for the file.
///
/// reqwest follows a redirect only when its `Location` is a valid address. Wago.io's file
/// server sends one with raw spaces (`omnicd-v2.8.35 (1).zip`), so reqwest hands back the 3xx
/// with its small "Redirecting to..." page. This reads `Location` the way a browser does, which
/// encodes the spaces, and fetches it with a new client that follows no redirects on its own,
/// so every later hop is checked here too and no key or token goes to the new address. A
/// redirect still left after that is an error.
pub(crate) async fn follow_download_redirects(
    mut response: Response,
    map_error: fn(reqwest::Error) -> SourceError,
) -> Result<Response, SourceError> {
    let mut client = None;
    for _ in 0..MAX_FOLLOWED_REDIRECTS {
        if !response.status().is_redirection() {
            return checked_after_redirect(response, client.is_some());
        }
        let Some(next) = redirect_target(
            response.status(),
            response.url(),
            response.headers().get(LOCATION),
        ) else {
            return Err(stopped_at_redirect(response.status()));
        };
        let client = match &client {
            Some(client) => client,
            None => client.insert(
                client_builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                    .map_err(map_error)?,
            ),
        };
        response = client.get(next).send().await.map_err(map_error)?;
    }
    if response.status().is_redirection() {
        return Err(stopped_at_redirect(response.status()));
    }
    checked_after_redirect(response, true)
}

/// A 401 or 403 from the address LemonUp followed itself can't be about the key or token,
/// which was never sent there, so it is not left to the source to call a rejected key.
fn checked_after_redirect(response: Response, followed: bool) -> Result<Response, SourceError> {
    let status = response.status();
    if followed && matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
        return Err(SourceError::new(
            SourceErrorKind::Other,
            format!("the file server refused the download ({status})"),
        ));
    }
    Ok(response)
}

/// Where a `status` redirect from `current` points, resolved and encoded the way a browser
/// does. `None` for a status that is not a redirect to follow (300, 304, 305), when there is no
/// usable address or it is `current` again, and when it would leave HTTPS.
fn redirect_target(
    status: StatusCode,
    current: &Url,
    location: Option<&HeaderValue>,
) -> Option<Url> {
    if !matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
        return None;
    }
    let location = std::str::from_utf8(location?.as_bytes()).ok()?;
    let mut next = current.join(location).ok()?;
    next.set_fragment(None);
    let mut here = current.clone();
    here.set_fragment(None);
    (redirect_allowed(current, &next) && next != here).then_some(next)
}

fn stopped_at_redirect(status: StatusCode) -> SourceError {
    SourceError::new(
        SourceErrorKind::Other,
        format!("the download stopped at a redirect ({status}) instead of the file"),
    )
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::source_error::{SourceError, SourceErrorKind};

    #[test]
    fn the_shared_builder_builds() {
        client_builder().build().expect("client builds");
    }

    #[test]
    fn a_link_without_a_scheme_is_read_as_https_only_on_its_own_site() {
        for (value, link) in [
            ("github.com/owner/repo", "https://github.com/owner/repo"),
            (
                "www.github.com/owner/repo",
                "https://www.github.com/owner/repo",
            ),
            ("GitHub.com/Owner/Repo", "https://GitHub.com/Owner/Repo"),
            ("  github.com/owner/repo ", "https://github.com/owner/repo"),
            ("github.com", "https://github.com"),
            // A scheme later in the link is not the link's own.
            (
                "github.com/owner/repo?from=https://example.com",
                "https://github.com/owner/repo?from=https://example.com",
            ),
        ] {
            assert_eq!(with_https(value, "github.com"), link, "{value}");
        }
        // A link that has a scheme keeps it, and nothing else gets one: another site, a
        // name that only ends like the site, a user name in front, or plain words.
        for value in [
            "https://github.com/owner/repo",
            "http://github.com/owner/repo",
            "HTTPS://github.com/owner/repo",
            "github.com:443/owner/repo",
            "example.com/owner/repo",
            "notgithub.com/owner/repo",
            ".github.com/owner/repo",
            "github.com@example.com/owner/repo",
            "example.com@www.github.com/owner/repo",
            "example.com/github.com/owner/repo",
            // `Url` reads a backslash as a slash, so this is a link to example.com.
            "example.com\\owner\\.github.com/repo",
            "//github.com/owner/repo",
            "owner/repo",
            "github.com is down",
            "",
        ] {
            assert_eq!(with_https(value, "github.com"), value, "{value}");
        }
    }

    #[test]
    fn a_host_is_a_site_or_a_part_of_it_not_a_name_that_ends_like_it() {
        for host in ["wago.io", "addons.wago.io", "a.b.wago.io"] {
            assert!(host_is(host, "wago.io"), "{host}");
        }
        for host in [
            "notwago.io",
            ".wago.io",
            "wago.io.example.com",
            "example.com",
            "",
        ] {
            assert!(!host_is(host, "wago.io"), "{host}");
        }
    }

    #[tokio::test]
    async fn a_server_that_never_answers_times_out_as_no_connection() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("address");
        // Accept the connection and hold it open without ever responding.
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.expect("accept");
            tokio::time::sleep(Duration::from_secs(10)).await;
            drop(socket);
        });

        let client = client_builder_with(Duration::from_secs(5), Duration::from_millis(200))
            .build()
            .expect("client builds");
        let started = Instant::now();
        let error = client
            .get(format!("http://{address}/"))
            .send()
            .await
            .expect_err("the server never answers");

        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(error.is_timeout());
        assert_eq!(
            SourceError::from_reqwest(error).kind,
            SourceErrorKind::NoConnection
        );
        server.abort();
    }

    #[tokio::test]
    async fn a_429_pauses_the_source_until_its_retry_after() {
        let dir = tempfile::tempdir().expect("tempdir");
        crate::source_pause::use_file(dir.path().join("source-pauses.json"));
        let server = test_server::serve(vec![test_server::response(
            "429 Too Many Requests",
            &["Retry-After: 120"],
            b"slow down",
        )]);
        let client = client_builder().build().expect("client builds");
        let response = client
            .get(server.url("/addons"))
            .send()
            .await
            .expect("send");
        let before = OffsetDateTime::now_utc();
        let error = ensure_success(response, SourceKind::Wago, SourceError::from_reqwest)
            .expect_err("a 429 is an error");

        assert_eq!(error.kind, SourceErrorKind::SlowDown);
        assert!(!error.skipped);
        let retry_at = error.retry_at.expect("Retry-After names a time");
        let wait = retry_at - before;
        assert!(
            wait > time::Duration::seconds(110) && wait <= time::Duration::seconds(121),
            "{wait}"
        );
        // The next request to Wago.io is not sent.
        let skipped = crate::source_pause::guard(SourceKind::Wago).expect_err("paused");
        assert!(skipped.skipped);
        assert!(crate::source_pause::guard(SourceKind::Tukui).is_ok());
    }

    #[tokio::test]
    async fn a_429_without_retry_after_pauses_nothing_across_runs() {
        let dir = tempfile::tempdir().expect("tempdir");
        crate::source_pause::use_file(dir.path().join("source-pauses.json"));
        let server = test_server::serve(vec![
            test_server::response("429 Too Many Requests", &[], b"slow down"),
            test_server::response("500 Internal Server Error", &["Retry-After: 60"], b"oops"),
        ]);
        let client = client_builder().build().expect("client builds");
        let response = client.get(server.url("/a")).send().await.expect("send");
        let error = ensure_success(
            response,
            SourceKind::Tukui,
            SourceError::from_keyless_reqwest,
        )
        .expect_err("a 429 is an error");
        assert_eq!(error.kind, SourceErrorKind::SlowDown);
        assert_eq!(error.retry_at, None);
        assert!(crate::source_pause::guard(SourceKind::Tukui).is_ok());

        // Only a 429 asks LemonUp to slow down, whatever else a response sends.
        let response = client.get(server.url("/b")).send().await.expect("send");
        let error = ensure_success(
            response,
            SourceKind::Tukui,
            SourceError::from_keyless_reqwest,
        )
        .expect_err("a 500 is an error");
        assert_eq!(error.kind, SourceErrorKind::Other);
        assert!(crate::source_pause::guard(SourceKind::Tukui).is_ok());
    }

    #[test]
    fn retry_after_reads_seconds_and_http_dates() {
        let now = OffsetDateTime::from_unix_timestamp(1_700_000_000).expect("now");
        let headers = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(RETRY_AFTER, HeaderValue::from_str(value).expect("header"));
            headers
        };
        assert_eq!(
            retry_after(&headers("30"), now),
            Some(now + time::Duration::seconds(30))
        );
        assert_eq!(
            retry_after(&headers("Tue, 14 Nov 2023 22:20:00 GMT"), now),
            Some(OffsetDateTime::from_unix_timestamp(1_700_000_400).expect("date"))
        );
        assert_eq!(retry_after(&headers("soon"), now), None);
        assert_eq!(retry_after(&HeaderMap::new(), now), None);
    }

    #[tokio::test]
    async fn a_redirect_to_an_address_with_a_raw_space_is_followed_without_the_key() {
        let server = test_server::serve(vec![
            test_server::redirect("/files/omnicd-v2.8.35 (1).zip"),
            test_server::ok(b"PK\x03\x04 the zip"),
        ]);
        let client = client_builder().build().expect("client builds");
        let response = client
            .get(server.url("/download/omnicd"))
            .bearer_auth("secret-key")
            .send()
            .await
            .expect("send");
        // reqwest can't read the address, so it hands back the redirect page.
        assert_eq!(response.status(), StatusCode::FOUND);

        let response = follow_download_redirects(response, SourceError::from_reqwest)
            .await
            .expect("followed");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.bytes().await.expect("body").as_ref(),
            b"PK\x03\x04 the zip"
        );

        let requests = server.requests();
        assert_eq!(requests.len(), 2);
        assert!(requests[0].starts_with("GET /download/omnicd HTTP/1.1\r\n"));
        assert!(test_server::has_header(&requests[0], "authorization"));
        assert!(requests[1].starts_with("GET /files/omnicd-v2.8.35%20(1).zip HTTP/1.1\r\n"));
        assert!(!test_server::has_header(&requests[1], "authorization"));
    }

    #[tokio::test]
    async fn every_hop_after_a_followed_redirect_is_followed_and_checked_here() {
        let server = test_server::serve(vec![
            test_server::redirect("/files/a b.zip"),
            test_server::redirect("/files/final.zip"),
            test_server::ok(b"PK\x03\x04 the zip"),
        ]);
        let client = client_builder().build().expect("client builds");
        let response = client
            .get(server.url("/download"))
            .send()
            .await
            .expect("send");

        let response = follow_download_redirects(response, SourceError::from_reqwest)
            .await
            .expect("followed");
        assert_eq!(
            response.bytes().await.expect("body").as_ref(),
            b"PK\x03\x04 the zip"
        );
        let requests = server.requests();
        assert_eq!(requests.len(), 3);
        assert!(requests[2].starts_with("GET /files/final.zip HTTP/1.1\r\n"));
    }

    #[tokio::test]
    async fn a_redirect_without_an_address_is_an_error_not_the_file() {
        let server = test_server::serve(vec![test_server::response(
            "302 Found",
            &[],
            b"Redirecting to...",
        )]);
        let client = client_builder().build().expect("client builds");
        let response = client
            .get(server.url("/download"))
            .send()
            .await
            .expect("send");

        let error = follow_download_redirects(response, SourceError::from_reqwest)
            .await
            .expect_err("a redirect page is not the file");
        assert_eq!(error.kind, SourceErrorKind::Other);
        assert!(error.detail.contains("redirect"), "{}", error.detail);
    }

    #[tokio::test]
    async fn a_refusal_from_the_followed_address_is_not_a_rejected_key() {
        let server = test_server::serve(vec![
            test_server::redirect("/files/a b.zip"),
            test_server::response("403 Forbidden", &[], b"expired"),
        ]);
        let client = client_builder().build().expect("client builds");
        let response = client
            .get(server.url("/download"))
            .bearer_auth("secret-key")
            .send()
            .await
            .expect("send");

        let error = follow_download_redirects(response, SourceError::from_reqwest)
            .await
            .expect_err("refused");
        assert_eq!(error.kind, SourceErrorKind::Other);
        assert!(error.detail.contains("403"), "{}", error.detail);
    }

    #[tokio::test]
    async fn redirects_that_never_end_are_an_error() {
        let server = test_server::serve(
            (0..=MAX_FOLLOWED_REDIRECTS)
                .map(|hop| test_server::redirect(&format!("/again and again {hop}")))
                .collect(),
        );
        let client = client_builder().build().expect("client builds");
        let response = client
            .get(server.url("/download"))
            .send()
            .await
            .expect("send");

        let error = follow_download_redirects(response, SourceError::from_reqwest)
            .await
            .expect_err("never reaches a file");
        assert!(error.detail.contains("redirect"), "{}", error.detail);
        assert_eq!(server.requests().len(), MAX_FOLLOWED_REDIRECTS + 1);
    }

    #[test]
    fn a_redirect_never_leaves_https() {
        let url = |value: &str| Url::parse(value).expect("url");
        let https = url("https://addons.wago.io/external/download/1");
        let http = url("http://127.0.0.1:1/download");
        assert!(redirect_allowed(&https, &url("https://cdn.wago.io/a.zip")));
        assert!(redirect_allowed(&https, &url("https://example.com/a.zip")));
        assert!(!redirect_allowed(&https, &url("http://cdn.wago.io/a.zip")));
        assert!(!redirect_allowed(
            &https,
            &url("http://addons.wago.io/a.zip")
        ));
        assert!(!redirect_allowed(&https, &url("ftp://cdn.wago.io/a.zip")));
        // A server on this computer in a test.
        assert!(redirect_allowed(&http, &url("http://127.0.0.1:1/a.zip")));
        assert!(redirect_allowed(&http, &url("https://cdn.wago.io/a.zip")));
    }

    #[tokio::test]
    async fn a_redirect_the_client_can_read_is_still_followed_by_the_client() {
        let server = test_server::serve(vec![
            test_server::redirect("/files/final.zip"),
            test_server::ok(b"PK\x03\x04 the zip"),
        ]);
        let client = client_builder().build().expect("client builds");
        let response = client
            .get(server.url("/download"))
            .send()
            .await
            .expect("send");

        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.url().path().ends_with("/files/final.zip"));
        assert_eq!(server.requests().len(), 2);
    }

    #[test]
    fn a_redirect_address_is_resolved_like_a_browser_and_never_leaves_https() {
        let https = Url::parse("https://addons.wago.io/external/download/1?x=1").expect("url");
        let target = |location: &str| {
            redirect_target(
                StatusCode::FOUND,
                &https,
                Some(&HeaderValue::from_str(location).expect("header")),
            )
            .map(String::from)
        };
        assert_eq!(
            target("https://cdn.wago.io/a/omnicd-v2.8.35 (1).zip").as_deref(),
            Some("https://cdn.wago.io/a/omnicd-v2.8.35%20(1).zip")
        );
        assert_eq!(
            target("/files/a b.zip").as_deref(),
            Some("https://addons.wago.io/files/a%20b.zip")
        );
        assert_eq!(target("http://cdn.wago.io/a.zip"), None);
        assert_eq!(target("ftp://cdn.wago.io/a.zip"), None);
        assert_eq!(redirect_target(StatusCode::FOUND, &https, None), None);
        // An empty or fragment-only address is the same one again.
        assert_eq!(target(""), None);
        assert_eq!(target("#top"), None);
        // Only 301, 302, 303, 307 and 308 are followed.
        let elsewhere = HeaderValue::from_static("https://cdn.wago.io/a.zip");
        for status in [300, 304, 305] {
            let status = StatusCode::from_u16(status).expect("status");
            assert_eq!(redirect_target(status, &https, Some(&elsewhere)), None);
        }
        for status in [301, 303, 307, 308] {
            let status = StatusCode::from_u16(status).expect("status");
            assert!(redirect_target(status, &https, Some(&elsewhere)).is_some());
        }

        let http = Url::parse("http://127.0.0.1:1/download").expect("url");
        assert_eq!(
            redirect_target(
                StatusCode::FOUND,
                &http,
                Some(&HeaderValue::from_static("http://127.0.0.1:1/a.zip"))
            )
            .map(String::from)
            .as_deref(),
            Some("http://127.0.0.1:1/a.zip")
        );
    }
}

/// A server on localhost that answers each connection with the next of a list of responses
/// and keeps the requests it got, for download tests.
#[cfg(test)]
pub(crate) mod test_server {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpListener};
    use std::sync::{Arc, Mutex};

    pub(crate) struct TestServer {
        address: SocketAddr,
        requests: Arc<Mutex<Vec<String>>>,
    }

    impl TestServer {
        pub(crate) fn url(&self, path: &str) -> String {
            format!("http://{}{path}", self.address)
        }

        /// The requests answered so far, head only.
        pub(crate) fn requests(&self) -> Vec<String> {
            self.requests.lock().expect("requests").clone()
        }
    }

    pub(crate) fn serve(responses: Vec<Vec<u8>>) -> TestServer {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("address");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&requests);
        std::thread::spawn(move || {
            for response in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut request = Vec::new();
                let mut chunk = [0_u8; 1024];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(read) => request.extend_from_slice(&chunk[..read]),
                    }
                }
                kept.lock()
                    .expect("requests")
                    .push(String::from_utf8_lossy(&request).into_owned());
                let _ = stream.write_all(&response);
            }
        });
        TestServer { address, requests }
    }

    pub(crate) fn response(status: &str, headers: &[&str], body: &[u8]) -> Vec<u8> {
        let mut head = format!("HTTP/1.1 {status}\r\n");
        for header in headers {
            head.push_str(header);
            head.push_str("\r\n");
        }
        head.push_str(&format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        ));
        let mut response = head.into_bytes();
        response.extend_from_slice(body);
        response
    }

    /// A 302 to `location` on the same server, sent exactly as given (spaces and all), with
    /// the small page Wago.io's file server sends along.
    pub(crate) fn redirect(location: &str) -> Vec<u8> {
        response(
            "302 Found",
            &[
                &format!("Location: {location}"),
                "Content-Type: text/html; charset=utf-8",
            ],
            format!("Redirecting to {location}").as_bytes(),
        )
    }

    pub(crate) fn ok(body: &[u8]) -> Vec<u8> {
        response("200 OK", &["Content-Type: application/zip"], body)
    }

    pub(crate) fn has_header(request: &str, name: &str) -> bool {
        request
            .lines()
            .filter_map(|line| line.split_once(':'))
            .any(|(header, _)| header.trim().eq_ignore_ascii_case(name))
    }
}
