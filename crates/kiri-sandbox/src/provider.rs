//! The adapter trait: one implementation per provider.

use crate::{
    Capabilities, Capability, CreateRequest, Credential, Error, ExecRequest, ExecResult,
    ProviderSandbox, Result, State,
};

/// Turns Kiri's sandbox calls into one provider's API. It holds no policy and stores no keys.
pub trait Provider: Send + Sync {
    /// The provider's name in requests and configuration: `docker`, `e2b`, ...
    fn id(&self) -> &'static str;

    fn capabilities(&self) -> Capabilities;

    fn create(&self, cred: &Credential, req: &CreateRequest) -> Result<ProviderSandbox>;
    fn exec(
        &self,
        cred: &Credential,
        sb: &ProviderSandbox,
        req: &ExecRequest,
    ) -> Result<ExecResult>;
    fn read_file(&self, cred: &Credential, sb: &ProviderSandbox, path: &str) -> Result<Vec<u8>>;
    fn write_file(
        &self,
        cred: &Credential,
        sb: &ProviderSandbox,
        path: &str,
        data: &[u8],
    ) -> Result<()>;
    fn status(&self, cred: &Credential, sb: &ProviderSandbox) -> Result<State>;
    fn destroy(&self, cred: &Credential, sb: &ProviderSandbox) -> Result<()>;

    fn pause(&self, _cred: &Credential, _sb: &ProviderSandbox) -> Result<()> {
        Err(Error::Unsupported(Capability::PauseResume))
    }

    fn resume(&self, _cred: &Credential, _sb: &ProviderSandbox) -> Result<()> {
        Err(Error::Unsupported(Capability::PauseResume))
    }
}
