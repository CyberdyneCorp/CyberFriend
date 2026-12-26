use async_trait::async_trait;

use super::Shared;
use crate::ports::accounts::{AccountProvisioner, ProvisioningFailed, ProvisioningRequest};

/// Accepts and keeps every request, unless told to refuse.
#[derive(Debug, Default)]
pub struct RecordingProvisioner {
    pub sent: Shared<Vec<ProvisioningRequest>>,
    pub refusal: Shared<Option<ProvisioningFailed>>,
}

#[async_trait]
impl AccountProvisioner for RecordingProvisioner {
    async fn request_account(
        &self,
        request: &ProvisioningRequest,
    ) -> Result<(), ProvisioningFailed> {
        if let Some(refusal) = self.refusal.get() {
            return Err(refusal);
        }
        self.sent.lock().push(request.clone());
        Ok(())
    }
}
