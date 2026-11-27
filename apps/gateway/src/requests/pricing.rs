//! The price list a call is charged by: one currency, one clock and the
//! rates of each model by its name, as the config's `[pricing]` writes
//! them. Every provider serves the same model at the same price: the
//! name is what a bill prices, not where a call went.
//!
//! A call is charged as its provider reports its usage, a report at a
//! time, so a retry and a race's loser are charged as their own calls,
//! as a bill would price them. A model the list prices not is charged
//! nothing. What a charge is worth is in the list's currency: it is not
//! a US dollar figure unless the list says so.

use std::collections::HashMap;

use crate::config::{EntryRates, PricingConfig, Rates};

/// The minutes an hour of the list's clock has: every span keeps whole
/// hours.
const HOUR_MINUTES: i64 = 60;

/// The config's price list: the currency its rates are of, the clock
/// its spans are of, and each model's rates by the name a request's
/// `model` says. Shared as an `Arc` between the plugin that charges by
/// it and the statistics that estimate with it.
#[derive(Debug, Clone)]
pub struct PriceTable {
    /// The currency the prices are of, as the API and UI show it.
    pub currency: String,
    /// The fixed UTC offset of the list's clock, in minutes.
    utc_offset_minutes: i64,
    /// The models the list prices, by their names as a request may say
    /// them.
    models: HashMap<String, EntryRates>,
}

impl PriceTable {
    /// The list the config's `[pricing]` writes, `None` when it prices
    /// no model.
    pub(super) fn of_config(config: &PricingConfig) -> Option<Self> {
        if config.models.is_empty() {
            return None;
        }
        Some(Self {
            currency: config.currency().to_owned(),
            utc_offset_minutes: config.utc_offset_minutes(),
            models: config.entries().into_iter().collect(),
        })
    }

    /// An empty list: it prices nothing.
    #[cfg(test)]
    pub(super) fn empty(currency: impl Into<String>) -> Self {
        Self {
            currency: currency.into(),
            utc_offset_minutes: 0,
            models: HashMap::new(),
        }
    }

    /// The rates `name`'s entry charges a minute of the list's clock:
    /// its off-peak rates in its spans, its peak rates in the rest of
    /// the day.
    fn rates_at(&self, name: &str, minute: i64) -> Option<Rates> {
        let entry = self.entry_of(name)?;
        // The minute in the list's own clock, as a minute of its day.
        // The offset is fixed, so this is arithmetic, and a minute
        // before the epoch lands in its own day.
        let local = minute + self.utc_offset_minutes;
        let of_day = local.rem_euclid(24 * HOUR_MINUTES);
        let off_peak = entry
            .spans
            .iter()
            .any(|&(from, to)| of_day >= from && of_day < to);
        Some(match entry.off_peak {
            Some(rates) if off_peak => rates,
            _ => entry.peak,
        })
    }

    /// The model `name` names, by its own names, with or without a
    /// `vendor/` prefix: `glm-5.3` or `zai/glm-5.3`.
    fn entry_of(&self, name: &str) -> Option<&EntryRates> {
        if let Some(entry) = self.models.get(name) {
            return Some(entry);
        }
        // An entry named `vendor/glm-5.3` is priced by `glm-5.3` too.
        if let Some((_, tail)) = name.rsplit_once('/')
            && let Some(entry) = self.models.get(tail)
        {
            return Some(entry);
        }
        // And `zai/glm-5.3` prices an entry named just `glm-5.3`.
        self.models
            .iter()
            .find(|(own, _)| own.rsplit_once('/').is_some_and(|(_, tail)| tail == name))
            .map(|(_, entry)| entry)
    }

    /// The tokens a report or a bucket holds, as they charge them.
    ///
    /// The cache's part of the input is clamped to it as the metrics
    /// do, so a provider's odd report cannot price air.
    pub(crate) fn worth(&self, name: &str, minute: i64, tokens: Tokens) -> Option<f64> {
        let rates = self.rates_at(name, minute)?;
        let mut plain = tokens.input;
        let cached = tokens.cached.min(plain);
        plain -= cached;
        let cache_write = tokens.cache_write.min(plain);
        plain -= cache_write;
        let worth = plain as f64 * rates.input
            + cached as f64 * rates.cached_input
            + cache_write as f64 * rates.cache_write
            + tokens.output as f64 * rates.output;
        Some(worth / 1_000_000.0)
    }
}

/// The tokens a call's report or a statistics bucket holds.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Tokens {
    pub input: u64,
    /// Of `input`, those read from a cache.
    pub cached: u64,
    /// Of `input`, those written to a cache.
    pub cache_write: u64,
    pub output: u64,
}

/// What a model's tokens of an epoch minute were worth, in the list's
/// currency, `None` when it prices none of the model's names.
pub(super) fn estimate<'a>(
    table: &'a PriceTable,
    name: &str,
    minute: i64,
    tokens: Tokens,
) -> Option<(&'a str, f64)> {
    table
        .worth(name, minute, tokens)
        .map(|worth| (table.currency.as_str(), worth))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// One entry's rates, per million tokens, its cache's two reads at
    /// one rate.
    fn rates(input: f64, output: f64, cache: f64) -> Rates {
        Rates {
            input,
            output,
            cached_input: cache,
            cache_write: cache,
        }
    }

    /// DeepSeek's list, as it published 2026-02-20 and the old built-in
    /// table held it: prices in 元 (CNY) per million tokens, its clock
    /// Beijing's (UTC+8), the minutes 0:30 to 16:30 of its day off-peak
    /// and the rest peak.
    fn deepseek() -> PriceTable {
        let entry = |peak: Rates, off_peak: Rates| EntryRates {
            peak,
            off_peak: Some(off_peak),
            spans: vec![(30, 16 * HOUR_MINUTES + 30)],
        };
        PriceTable {
            currency: "cny".to_owned(),
            utc_offset_minutes: 8 * HOUR_MINUTES,
            models: HashMap::from([
                (
                    "deepseek-chat".to_owned(),
                    entry(rates(2.0, 8.0, 0.04), rates(1.0, 4.0, 0.02)),
                ),
                (
                    "deepseek-reasoner".to_owned(),
                    entry(rates(9.0, 27.0, 0.30), rates(4.5, 13.5, 0.15)),
                ),
            ]),
        }
    }

    /// The UTC epoch minute whose Beijing time is `hour`:`minute` of its
    /// day.
    fn beijing(hour: i64, minute: i64) -> i64 {
        hour * HOUR_MINUTES + minute - 8 * HOUR_MINUTES
    }

    #[test]
    fn the_off_peak_spans_the_minutes_the_list_says() {
        let table = deepseek();
        let at = |minute| table.rates_at("deepseek-chat", minute).unwrap().input;
        assert_eq!(at(beijing(0, 29)), 2.0, "0:29 is peak");
        assert_eq!(at(beijing(0, 30)), 1.0, "0:30 turns off-peak");
        assert_eq!(at(beijing(16, 29)), 1.0, "16:29 is off-peak");
        assert_eq!(at(beijing(16, 30)), 2.0, "16:30 is peak again");
        assert_eq!(at(beijing(23, 59)), 2.0);
        assert_eq!(at(beijing(12, 0)), 1.0, "midday is off-peak");
    }

    #[test]
    fn every_minute_of_a_day_is_priced() {
        let table = deepseek();
        for minute in 0..24 * HOUR_MINUTES {
            let rates = table
                .rates_at("deepseek-chat", beijing(0, 0) + minute)
                .unwrap();
            let off_peak = (30..16 * HOUR_MINUTES + 30).contains(&minute);
            assert_eq!(rates.input, if off_peak { 1.0 } else { 2.0 });
        }
    }

    #[test]
    fn a_minute_before_the_epoch_is_priced_in_its_own_day() {
        let table = deepseek();
        // The 480 minutes before the epoch are 0:00 to 7:59 of DeepSeek's
        // first day: the peak of 0:00 to 0:29, then the off-peak.
        for minute in -8 * HOUR_MINUTES..-8 * HOUR_MINUTES + 30 {
            let rates = table.rates_at("deepseek-chat", minute).unwrap();
            assert_eq!(rates.input, 2.0, "minute {minute}");
        }
        for minute in -8 * HOUR_MINUTES + 30..0 {
            let rates = table.rates_at("deepseek-chat", minute).unwrap();
            assert_eq!(rates.input, 1.0, "minute {minute}");
        }
    }

    #[test]
    fn the_cache_rates_cover_their_part_of_the_input() {
        let table = deepseek();
        // 1M in (0.2M read from a cache, 0.1M written to one), 0.5M out,
        // off-peak.
        let tokens = Tokens {
            input: 1_000_000,
            cached: 200_000,
            cache_write: 100_000,
            output: 500_000,
        };
        let (currency, worth) =
            estimate(&table, "deepseek-chat", beijing(8, 0), tokens).expect("a priced model");
        assert_eq!(currency, "cny");
        // 0.7M plain input at 1, 0.2M read at 0.02, 0.1M written at 0.02,
        // 0.5M out at 4.
        let wants = 0.7 * 1.0 + 0.3 * 0.02 + 0.5 * 4.0;
        assert!((worth - wants).abs() < 1e-9, "{worth} != {wants}");
    }

    #[test]
    fn a_cache_count_beyond_its_input_is_clamped() {
        let table = deepseek();
        let tokens = Tokens {
            input: 10,
            cached: 90,
            cache_write: 0,
            output: 0,
        };
        let (_, worth) =
            estimate(&table, "deepseek-chat", beijing(8, 0), tokens).expect("a priced model");
        let wants = 10.0 * 0.02 / 1_000_000.0;
        assert!((worth - wants).abs() < 1e-18, "{worth} != {wants}");
    }

    #[test]
    fn a_model_is_matched_with_or_without_a_vendor_prefix() {
        let table = deepseek();
        let tokens = Tokens {
            input: 1_000_000,
            ..Tokens::default()
        };
        let worth = |name| estimate(&table, name, beijing(8, 0), tokens).map(|(_, worth)| worth);
        assert!((worth("deepseek-chat").unwrap() - 1.0).abs() < 1e-9);
        assert!((worth("deepseek/deepseek-chat").unwrap() - 1.0).abs() < 1e-9);
        assert!(worth("deepseek-chat-v3").is_none(), "a different model");
        assert!(worth("gpt-4o").is_none(), "no list prices it");
        assert!(worth("").is_none());
    }

    #[test]
    fn a_reasoner_costs_what_its_column_says() {
        let table = deepseek();
        let tokens = Tokens {
            input: 1_000_000,
            cached: 0,
            cache_write: 0,
            output: 1_000_000,
        };
        // Peak: 9 元 in, 27 元 out.
        let (_, worth) =
            estimate(&table, "deepseek-reasoner", beijing(20, 0), tokens).expect("a priced model");
        assert!((worth - 36.0).abs() < 1e-9, "{worth} != 36");
    }

    #[test]
    fn a_read_and_a_write_of_a_cache_price_at_their_own_rates() {
        let entry = EntryRates {
            peak: Rates {
                input: 8.0,
                output: 28.0,
                cached_input: 2.0,
                cache_write: 0.0,
            },
            off_peak: None,
            spans: Vec::new(),
        };
        let table = PriceTable {
            currency: "cny".to_owned(),
            utc_offset_minutes: 0,
            models: HashMap::from([("glm-5.3".to_owned(), entry)]),
        };
        let tokens = Tokens {
            input: 1_000_000,
            cached: 400_000,
            cache_write: 100_000,
            output: 1_000_000,
        };
        let (_, worth) = estimate(&table, "glm-5.3", 0, tokens).expect("a priced model");
        // 0.5M plain in at 8, 0.4M read at 2, 0.1M written for free,
        // 1M out at 28: a limited-time free store prices nothing.
        let wants = 0.5 * 8.0 + 0.4 * 2.0 + 0.1 * 0.0 + 1.0 * 28.0;
        assert!((worth - wants).abs() < 1e-9, "{worth} != {wants}");
    }

    #[test]
    fn an_empty_table_prices_nothing() {
        let table = PriceTable::empty("cny");
        let tokens = Tokens {
            input: 1_000_000,
            output: 1_000_000,
            ..Tokens::default()
        };
        assert!(estimate(&table, "glm-5.3", 0, tokens).is_none());
    }
}
