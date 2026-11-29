//! Images on the host: references, registry pulls and the blob store.

// Unsafe only in `proc`: two plain system calls with no pointers.
#![deny(unsafe_code)]

pub mod archive;
pub mod b64;
pub mod cancel;
pub mod compress;
pub mod config;
pub mod goflate;
mod connect;
pub mod diffid;
#[doc(hidden)]
pub mod fault;
pub mod jsonfile;
pub mod mirror;
mod proc;
pub mod reference;
pub mod registry;
pub mod roots;
mod stamps;
pub mod storage;
pub mod store;
pub mod tags;

pub use cancel::Cancel;
pub use config::{Insecure, RegistryConfig};
pub use connect::tls_config;
pub use mirror::Mirror;
pub use reference::Reference;
pub use registry::{
    Client, ConfigSource, Credentials, LooseCredentials, Platform, Progress, PushProgress, set_config_source,
    set_proxy_source,
};
pub use store::{Image, Layer, RunConfig, Store};
