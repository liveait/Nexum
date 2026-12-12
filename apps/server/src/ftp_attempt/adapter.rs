//! macOS registers the typed FTP session path by default. Synchronous task.start stays HTTP-only.
use super::*;
use nexum_core::nexum_engine::{EngineAdapter, EngineCapabilities, EngineTask};

pub(crate) struct Adapter;

impl EngineAdapter for Adapter {
    fn name(&self) -> &str {
        "ftp-session"
    }
    fn capabilities(&self) -> EngineCapabilities {
        EngineCapabilities {
            supported_protocols: &["ftp"],
            supports_pause: true,
            supports_resume: true,
            supports_remove: true,
            ..EngineCapabilities::BASIC
        }
    }
    fn ftp_session_factory(&self) -> Option<Arc<dyn FtpTransferSessionFactory>> {
        Some(Arc::new(ftp::FtpSessionFactory))
    }
    fn start(&mut self, _: &TaskId, _: &str, _: &str) -> Result<EngineTask, EngineError> {
        Err(EngineError::UnsupportedOperation("use a typed FTP session"))
    }
    fn pause(&mut self, _: &EngineTask) -> Result<(), EngineError> {
        Err(EngineError::UnsupportedOperation("use a typed FTP session"))
    }
    fn resume(&mut self, _: &EngineTask) -> Result<(), EngineError> {
        Err(EngineError::UnsupportedOperation("use a typed FTP session"))
    }
    fn remove(&mut self, _: &EngineTask) -> Result<(), EngineError> {
        Err(EngineError::UnsupportedOperation("use a typed FTP session"))
    }
    fn progress(&self, _: &EngineTask) -> Result<Progress, EngineError> {
        Err(EngineError::UnsupportedOperation("use a typed FTP session"))
    }
    fn state(&self, _: &EngineTask) -> Result<EngineTaskState, EngineError> {
        Err(EngineError::UnsupportedOperation("use a typed FTP session"))
    }
}
