use rong::*;
use std::cell::RefCell;
use std::sync::Arc;

thread_local! {
    static NETWORK_ACCESS_GUARD: RefCell<Box<dyn NetworkAccessGuard>> = RefCell::new(Box::new(DefaultNetworkAccessGuard));
}

pub trait NetworkAccessGuard {
    /// Check if access to the given domain is allowed
    /// Returns Ok(()) if access is granted, Err with error message if denied
    fn check_access(&self, domain: &str) -> JSResult<()>;

    /// The part of the policy that sees whole URLs and addresses. An allowed name can still
    /// resolve into the local network, so a host that forbids that refuses the address in
    /// [`rong_rt::http::NetworkAccessGuard::check_resolved_address`], before anything connects.
    ///
    /// Asked for once per `fetch` hop and once per `Rong.SSE`, then called for every URL,
    /// redirects and reconnects included, and every address, from any thread. A refusal
    /// rejects with `E_PERMISSION_DENIED`. A guarded request does not use the process-wide
    /// proxy. `None` leaves [`Self::check_access`] as the whole policy.
    fn runtime_guard(&self) -> Option<Arc<dyn rong_rt::http::NetworkAccessGuard>> {
        None
    }
}

#[derive(Default)]
struct DefaultNetworkAccessGuard;

impl NetworkAccessGuard for DefaultNetworkAccessGuard {
    fn check_access(&self, _domain: &str) -> JSResult<()> {
        Ok(()) // Allow all domains by default
    }
}

/// Set a custom network access guard for the current thread.
///
/// The fetch module forwards this policy into `rong_rt::http::RequestOptions`,
/// so the same guard is enforced by the underlying runtime request path.
/// This allows applications to implement custom network access control policies
///
/// # Example
/// ```rust
/// use rong_http::{set_network_access_guard, NetworkAccessGuard};
/// use rong::JSResult;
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

/// Grant network access for a specific domain
/// This function checks if the current network access guard allows access to the given domain
pub fn grant_network_access(domain: &str) -> JSResult<()> {
    NETWORK_ACCESS_GUARD.with(|guard| guard.borrow().check_access(domain))
}

pub(crate) fn runtime_guard() -> Option<Arc<dyn rong_rt::http::NetworkAccessGuard>> {
    NETWORK_ACCESS_GUARD.with(|guard| guard.borrow().runtime_guard())
}
