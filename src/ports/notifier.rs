use anyhow::Result;
use async_trait::async_trait;

use crate::domain::knife::{
    AutoBuyExecution, BoActionExecution, BuyOrderOpportunity, KnifeDeal,
};

/// Output port for delivering knife deal, Buy Order, and autonomous action alerts.
#[async_trait]
pub trait Notifier: Send + Sync {
    fn name(&self) -> &'static str;
    async fn notify_deal(&self, deal: &KnifeDeal) -> Result<()>;

    async fn notify_buy_order(&self, _opp: &BuyOrderOpportunity) -> Result<()> {
        Ok(())
    }

    async fn notify_auto_buy(&self, _exec: &AutoBuyExecution) -> Result<()> {
        Ok(())
    }

    async fn notify_bo_action(&self, _exec: &BoActionExecution) -> Result<()> {
        Ok(())
    }
}
