//! The host's network guard is asked about the server a script's `RedisClient` names.
use rong::network::{NetworkAccessGuard, set_network_access_guard_scoped};
use rong_redis::RedisClient;
use rong_rt::http::{HttpError, Uri};
use rong_test::*;
use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// Refuses the domain `refused.example`, and the addresses of `localhost` when asked to.
#[derive(Clone)]
struct Policy {
    refuses_localhost: bool,
}

impl NetworkAccessGuard for Policy {
    fn check_access(&self, domain: &str) -> JSResult<()> {
        if domain == "refused.example" {
            let message = format!("{domain} is not allowed");
            return Err(HostError::new(rong::error::E_PERMISSION_DENIED, message).into());
        }
        Ok(())
    }

    fn runtime_guard(&self) -> Option<Arc<dyn rong_rt::http::NetworkAccessGuard>> {
        Some(Arc::new(self.clone()))
    }
}

impl rong_rt::http::NetworkAccessGuard for Policy {
    fn check_access(&self, _uri: &Uri) -> Result<(), HttpError> {
        Ok(())
    }

    fn check_resolved_address(&self, host: &str, address: IpAddr) -> Result<(), HttpError> {
        if self.refuses_localhost && host == "localhost" && address.is_loopback() {
            return Err(HttpError::access_denied(format!("{host} is local")));
        }
        Ok(())
    }
}

const REFUSING: Policy = Policy {
    refuses_localhost: true,
};
const ALLOWING: Policy = Policy {
    refuses_localhost: false,
};

/// Answers the handshake, and one subscription to `news`.
async fn serve(mut socket: TcpStream) {
    let mut received = [0u8; 4096];
    while let Ok(read) = socket.read(&mut received).await {
        if read == 0 {
            return;
        }
        let commands = String::from_utf8_lossy(&received[..read]);
        let answer = if commands.contains("SUBSCRIBE") {
            "*3\r\n$9\r\nsubscribe\r\n$4\r\nnews\r\n:1\r\n".to_owned()
        } else {
            "+OK\r\n".repeat(commands.matches('*').count())
        };
        if socket.write_all(answer.as_bytes()).await.is_err() {
            return;
        }
    }
}

/// What `expression` gives under `guard`, and how many connections it opened. It may use `port`,
/// `connect(url)`, `subscribe(url)`, and `hosted`, a client the host made.
fn outcome(guard: Policy, expression: &str) -> (String, usize) {
    let script = format!(
        r#"(async () => {{
            const attempt = async work => {{
                try {{
                    await work();
                    return "connected";
                }} catch (e) {{
                    return [e.code, e.message].join(" | ");
                }}
            }};
            const connect = url => attempt(() => new Rong.RedisClient(url).connect());
            const subscribe = url => attempt(() => new Rong.RedisClient(url).subscribe("news"));
            return await {expression};
        }})()"#
    );
    let result = Arc::new(Mutex::new((String::new(), 0)));
    let out = result.clone();
    async_run!(move |ctx: JSContext| async move {
        rong_abort::init(&ctx)?;
        rong_redis::init(&ctx)?;

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("address").port();
        let accepted = Arc::new(AtomicUsize::new(0));
        let count = accepted.clone();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                count.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(serve(socket));
            }
        });
        ctx.global().set("port", port as i32)?;
        let hosted = RedisClient::new(format!("redis://localhost:{port}"));
        ctx.global().set("hosted", hosted.into_js_object(&ctx)?)?;

        let _guard = set_network_access_guard_scoped(Box::new(guard));
        let text: String = tokio::time::timeout(
            Duration::from_secs(20),
            ctx.eval_async(Source::from_bytes(script)),
        )
        .await
        .expect("the script must end")?;
        *out.lock().unwrap() = (text, accepted.load(Ordering::SeqCst));
        Ok(())
    });
    result.lock().unwrap().clone()
}

fn refused(reason: &str) -> (String, usize) {
    (format!("E_PERMISSION_DENIED | {reason}"), 0)
}

#[test]
fn a_name_is_refused_by_its_address() {
    for call in ["connect", "subscribe"] {
        let got = outcome(REFUSING, &format!("{call}(`redis://localhost:${{port}}`)"));
        assert_eq!(got, refused("localhost is local"), "{call}");
    }
}

#[test]
fn the_case_of_a_name_does_not_matter() {
    assert_eq!(
        outcome(REFUSING, "connect(`redis://LocalHost:${port}`)"),
        refused("localhost is local")
    );
    assert_eq!(
        outcome(ALLOWING, "connect(`redis://REFUSED.example:${port}`)"),
        refused("refused.example is not allowed")
    );
}

#[test]
fn a_domain_is_refused() {
    assert_eq!(
        outcome(ALLOWING, "subscribe(`redis://refused.example:${port}`)"),
        refused("refused.example is not allowed")
    );
}

#[cfg(unix)]
#[test]
fn a_unix_socket_is_on_this_device() {
    assert_eq!(
        outcome(REFUSING, r#"connect("unix:///tmp/redis.sock")"#),
        refused("localhost is local")
    );
}

/// `localhost` may have an address nothing listens on; the next one is tried.
#[test]
fn an_allowed_server_is_reached() {
    for (call, url) in [
        ("connect", "redis://localhost"),
        ("subscribe", "redis://localhost"),
        ("connect", "redis://127.0.0.1"),
    ] {
        let (text, accepted) = outcome(ALLOWING, &format!("{call}(`{url}:${{port}}`)"));
        assert_eq!((text.as_str(), accepted), ("connected", 1), "{call} {url}");
    }
}

#[test]
fn a_client_the_host_made_is_not_judged() {
    let (text, _) = outcome(REFUSING, "attempt(() => hosted.connect())");
    assert_eq!(text, "connected");
}
