//! `Charger`: what each call to a provider costs, charged as it reports
//! its usage, at the config's `[pricing]` list.
//!
//! A call is priced at what the list says of the model it sent: a route's
//! pick, each step of a tool loop, a retry and a race's loser are each a
//! call of their own, so a request costs the sum of its calls. Each usage
//! report a call's provider sends is charged as it passes, before the
//! client hears it. A model the list prices not is charged nothing: its
//! request shows no cost, and its tokens stay in the statistics only.
//!
//! The list prices by a model's name alone: every provider serves the
//! same model at the same price, as one bill would have it.

use std::sync::Arc;

use respan_gateway_core::{Fault, Plugin, ProviderContext, async_trait};
use respan_gateway_plugin_pricing::{Used, model_sent, on_usage};

use super::RequestLog;
use super::epoch_minute;
use super::pricing::{PriceTable, Tokens};

/// The plugin: see the [module](self). Register it after the plugins that
/// choose a call's model, so it reads the model sent.
pub(crate) struct Charger {
    /// The list the calls are charged by, none when the config prices
    /// no model.
    prices: Option<Arc<PriceTable>>,
    /// The log the charges add to.
    log: Arc<RequestLog>,
}

impl Charger {
    /// Calls priced at their models' rates in `prices`, charged to `log`.
    pub(crate) fn new(prices: Option<Arc<PriceTable>>, log: Arc<RequestLog>) -> Self {
        Self { prices, log }
    }
}

#[async_trait]
impl Plugin for Charger {
    async fn on_provider(&self, px: &mut ProviderContext) -> Result<(), Fault> {
        let Some(prices) = self.prices.clone() else {
            return Ok(());
        };
        let model = model_sent(px).or_else(|| {
            // A live session names its model in its handshake.
            px.extensions()
                .get::<respan_gateway_realtime_ws::SessionModel>()
                .map(|m| m.0.clone())
        });
        let Some(model) = model else {
            return Ok(());
        };
        let extensions = px.extensions().clone();
        let log = self.log.clone();
        on_usage(
            px,
            Arc::new(move |used| {
                let tokens = match used {
                    Used::Usage(usage) => Tokens {
                        input: usage.input_tokens,
                        cached: usage.cached_input_tokens,
                        cache_write: usage.cache_write_input_tokens,
                        output: usage.output_tokens,
                    },
                    // The list prices tokens, not seconds of audio: a
                    // session's worth stays unestimated.
                    Used::Seconds(_) | Used::Duration(_) => return,
                };
                let minute = epoch_minute();
                if let Some(worth) = prices.worth(&model, minute, tokens) {
                    log.charge(&extensions, worth);
                }
            }),
        )
    }
}
