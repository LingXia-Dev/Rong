use rong::*;

mod body;
mod client;
mod fetch;
mod formdata;
mod header;
mod observer;
mod request;
mod response;
mod sse;

pub use body::{HostBody, HostBodyStream};
pub use request::{Request, RequestParts};
pub use response::{Response, ResponseParts};

pub use rong::network::{
    NetworkAccessGuard, set_network_access_guard, set_network_access_guard_scoped,
};

#[cfg(feature = "network-observer")]
pub use observer::{network_owner, set_network_owner};

pub fn init(ctx: &JSContext) -> JSResult<()> {
    header::init(ctx)?;
    formdata::init(ctx)?;
    response::init(ctx)?;
    request::init(ctx)?;
    fetch::init(ctx)?;
    sse::init(ctx)?;

    Ok(())
}
