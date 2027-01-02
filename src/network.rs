//! The host's say in where scripts connect: one policy per JS thread, asked by every module that
//! opens connections for a script.

use crate::{HostError, JSResult, error};
use std::cell::RefCell;
use std::sync::Arc;

thread_local! {
    static NETWORK_ACCESS_GUARD: RefCell<Box<dyn NetworkAccessGuard>> = RefCell::new(Box::new(DefaultNetworkAccessGuard));
}

/// Judges the connections scripts ask for: `fetch`, `Rong.SSE`, and the `Rong.S3Client` and
/// `Rong.RedisClient` they construct. A client the host made and injected is not asked about:
/// the host chose where it connects.
pub trait NetworkAccessGuard {
    /// Check if access to the given domain is allowed
    /// Returns Ok(()) if access is granted, Err with error message if denied
    fn check_access(&self, domain: &str) -> JSResult<()>;

    /// The part of the policy that sees whole URLs and addresses. An allowed name can still
    /// resolve into the local network, so a host that forbids that refuses the address in
    /// [`rong_rt::http::NetworkAccessGuard::check_resolved_address`], before anything connects.
    ///
    /// Asked for once per request, `Rong.SSE` or Redis connection, then called for every URL,
    /// redirects and reconnects included, and every address, from any thread. A refusal
    /// rejects with `E_PERMISSION_DENIED`, except that a `Rong.SSE` stream that has opened
    /// retries a refused address; to end it at its next reconnect, refuse its URL in the
    /// returned guard's `check_access`. A guarded request does not use the process-wide proxy.
    /// `None` leaves [`Self::check_access`] as the whole policy.
    fn runtime_guard(&self) -> Option<Arc<dyn rong_rt::http::NetworkAccessGuard>> {
        None
    }

    /// The guard of each `Worker` this thread's scripts start, which runs on a thread of its
    /// own. `None` refuses the worker every connection, unless the worker initializer sets a
    /// guard.
    fn worker_guard(&self) -> Option<Box<dyn NetworkAccessGuard + Send>> {
        None
    }
}

#[derive(Default)]
struct DefaultNetworkAccessGuard;

impl NetworkAccessGuard for DefaultNetworkAccessGuard {
    fn check_access(&self, _domain: &str) -> JSResult<()> {
        Ok(()) // Allow all domains by default
    }

    fn worker_guard(&self) -> Option<Box<dyn NetworkAccessGuard + Send>> {
        Some(Box::new(Self))
    }
}

/// For the workers of a guard that gives them none.
struct NoNetwork;

impl NetworkAccessGuard for NoNetwork {
    fn check_access(&self, _domain: &str) -> JSResult<()> {
        Err(HostError::new(
            error::E_PERMISSION_DENIED,
            "the host gives workers no network access",
        )
        .into())
    }
}

/// Set a custom network access guard for the current thread.
///
/// Asked by `rong_http` 0.9.3, `rong_redis` 0.9.1, `rong_s3` 0.9.2 and `rong_worker` 0.9.1, or
/// later. Older versions compile with this crate but do not ask it. `rong_modules` 0.9.2
/// requires those whose features are enabled.
///
/// # Example
/// ```rust
/// use rong::JSResult;
/// use rong::network::{NetworkAccessGuard, set_network_access_guard};
/// use rong_rt::http::{HttpError, Uri};
/// use std::{net::IpAddr, sync::Arc};
///
/// struct NoLoopback;
///
/// impl rong_rt::http::NetworkAccessGuard for NoLoopback {
///     fn check_access(&self, _uri: &Uri) -> Result<(), HttpError> {
///         Ok(())
///     }
///
///     fn check_resolved_address(&self, host: &str, address: IpAddr) -> Result<(), HttpError> {
///         if address.is_loopback() {
///             return Err(HttpError::access_denied(format!("{host} is on this device")));
///         }
///         Ok(())
///     }
/// }
///
/// struct RestrictedNetworkGuard;
///
/// impl NetworkAccessGuard for RestrictedNetworkGuard {
///     fn check_access(&self, domain: &str) -> JSResult<()> {
///         if domain == "api.example.com" || domain.ends_with(".example.com") {
///             Ok(())
///         } else {
///             Err(rong::HostError::new(rong::error::E_PERMISSION_DENIED, "Domain access denied").into())
///         }
///     }
///
///     fn runtime_guard(&self) -> Option<Arc<dyn rong_rt::http::NetworkAccessGuard>> {
///         Some(Arc::new(NoLoopback))
///     }
///
///     fn worker_guard(&self) -> Option<Box<dyn NetworkAccessGuard + Send>> {
///         Some(Box::new(RestrictedNetworkGuard))
///     }
/// }
///
/// set_network_access_guard(Box::new(RestrictedNetworkGuard));
/// ```
pub fn set_network_access_guard(guard: Box<dyn NetworkAccessGuard>) {
    NETWORK_ACCESS_GUARD.with(|g| {
        *g.borrow_mut() = guard;
    });
}

/// Scoped network access guard setter.
/// Restores the previous guard when the returned scope is dropped.
pub fn set_network_access_guard_scoped(
    guard: Box<dyn NetworkAccessGuard>,
) -> NetworkAccessGuardScope {
    let prev = NETWORK_ACCESS_GUARD.with(|g| std::mem::replace(&mut *g.borrow_mut(), guard));
    NetworkAccessGuardScope { prev: Some(prev) }
}

pub struct NetworkAccessGuardScope {
    prev: Option<Box<dyn NetworkAccessGuard>>,
}

impl Drop for NetworkAccessGuardScope {
    fn drop(&mut self) {
        if let Some(prev) = self.prev.take() {
            NETWORK_ACCESS_GUARD.with(|g| {
                *g.borrow_mut() = prev;
            });
        }
    }
}

/// For a module that connects for a script: whether this thread's guard allows `domain`. Ask it
/// first, then [`runtime_guard`] about the URL and its addresses.
pub fn check_access(domain: &str) -> JSResult<()> {
    NETWORK_ACCESS_GUARD.with(|guard| guard.borrow().check_access(domain))
}

/// [`NetworkAccessGuard::runtime_guard`] of this thread's guard.
pub fn runtime_guard() -> Option<Arc<dyn rong_rt::http::NetworkAccessGuard>> {
    NETWORK_ACCESS_GUARD.with(|guard| guard.borrow().runtime_guard())
}

/// The guard to set on the thread of a worker started from this one.
pub fn guard_for_worker() -> Box<dyn NetworkAccessGuard + Send> {
    NETWORK_ACCESS_GUARD
        .with(|guard| guard.borrow().worker_guard())
        .unwrap_or_else(|| Box::new(NoNetwork))
}
