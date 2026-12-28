use anyhow::Result;
use async_trait::async_trait;

use crate::domain::knife::KnifeDeal;

/// Output port for delivering knife deal alerts (Console, WhatsApp Cloud API, etc.).
#[async_trait]
pub trait Notifier: Send + Sync {
    fn name(&self) -> &'static str;
    async fn notify_deal(&self, deal: &KnifeDeal) -> Result<()>;
}
