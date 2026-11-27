//! A model's estimated worth: an internal price list of a few vendors,
//! each with the hours its prices change, so tokens the gateway moved are
//! worth something even when the config prices nothing.
//!
//! This is an estimate, not the pricing plugin's charge: the config's
//! `models.*.pricing` is what a bill says, and stays in `cost_usd`. A
//! model the list prices is estimated at the list's rates.

/// The minutes an hour of the list's clocks has: every one keeps whole
/// hours.
const HOUR_MINUTES: i64 = 60;

/// One model's prices, per million tokens, in its [`PriceList`]'s
/// currency. The cache rate covers a part of the input tokens; the rest
/// are plain input.
#[derive(Debug, Clone, Copy)]
struct Rates {
    /// Of each input token the provider served from its cache, and of
    /// each written to one: both are the cache's own business.
    cache: f64,
    /// Of each input token the cache took no part in.
    input: f64,
    /// Of each output token.
    output: f64,
}

/// A model of a [`PriceList`]: its names, its off-peak hours and the
/// rates of each half of its week.
#[derive(Debug, Clone, Copy)]
struct RatesOf {
    /// The model's names, as a request's `model` may say them.
    names: &'static [&'static str],
    /// The minutes of the list's day the off-peak rates run, each a
    /// `[from, to)` of minutes since its midnight.
    off_peak: &'static [(i64, i64)],
    /// The rates of those minutes.
    off_peak_rates: Rates,
    /// The rates of the rest of the day, holidays as weekdays.
    peak_rates: Rates,
}

/// A vendor's internal price list, as this gateway estimates with it.
#[derive(Debug, Clone, Copy)]
pub(super) struct PriceList {
    /// The currency the prices are of, as the API and UI show it.
    pub currency: &'static str,
    /// The fixed UTC offset of the list's clocks, in minutes: a vendor
    /// with summer time would need more than an offset, and has none
    /// here.
    utc_offset_minutes: i64,
    /// The models the list prices.
    models: &'static [RatesOf],
}

/// DeepSeek's list, as it published 2026-02-20: prices in 元 (CNY) per
/// million tokens, its clock Beijing's (UTC+8), the minutes 0:30 to 16:30
/// of its day off-peak and the rest peak. A model here is estimated at
/// these rates whatever the config prices it at.
static DEEPSEEK: PriceList = PriceList {
    currency: "cny",
    utc_offset_minutes: 8 * HOUR_MINUTES,
    models: &[
        RatesOf {
            names: &["deepseek-chat"],
            off_peak: &[(30, 16 * HOUR_MINUTES + 30)],
            off_peak_rates: Rates {
                cache: 0.02,
                input: 1.0,
                output: 4.0,
            },
            peak_rates: Rates {
                cache: 0.04,
                input: 2.0,
                output: 8.0,
            },
        },
        RatesOf {
            names: &["deepseek-reasoner"],
            off_peak: &[(30, 16 * HOUR_MINUTES + 30)],
            off_peak_rates: Rates {
                cache: 0.15,
                input: 4.5,
                output: 13.5,
            },
            peak_rates: Rates {
                cache: 0.30,
                input: 9.0,
                output: 27.0,
            },
        },
    ],
};

/// The lists, in the order the estimate asks them.
static LISTS: &[PriceList] = &[DEEPSEEK];

/// The model of `list` that `name` names, by its own names, with or
/// without a vendor's prefix: `deepseek-chat` or `deepseek/deepseek-chat`.
fn entry_of(list: &PriceList, name: &str) -> Option<&'static RatesOf> {
    list.models
        .iter()
        .find(|entry| entry.names.iter().any(|own| matches_name(name, own)))
}

/// Whether `name` names `own`: as it is, or with any `vendor/` prefix.
fn matches_name(name: &str, own: &str) -> bool {
    name == own || name.rsplit_once('/').is_some_and(|(_, tail)| tail == own)
}

/// The rates `entry` charges a minute of `list`'s clock: its off-peak
/// rates in its spans, its peak rates in the rest of the day.
fn rates_at(list: &PriceList, entry: &RatesOf, minute: i64) -> Rates {
    // The minute in the list's own clock, as a minute of its day. The
    // offset is fixed, so this is arithmetic, and a minute before the
    // epoch lands in its own day.
    let local = minute + list.utc_offset_minutes;
    let of_day = local.rem_euclid(24 * HOUR_MINUTES);
    let off_peak = entry
        .off_peak
        .iter()
        .any(|&(from, to)| of_day >= from && of_day < to);
    if off_peak {
        entry.off_peak_rates
    } else {
        entry.peak_rates
    }
}

/// What `list` prices a minute's tokens of a model at, `None` if it
/// prices none of its names.
fn worth_of(list: &PriceList, name: &str, minute: i64, tokens: Tokens) -> Option<f64> {
    let entry = entry_of(list, name)?;
    let rates = rates_at(list, entry, minute);
    // The cache's part of the input, clamped to it as the metrics do, so
    // a provider's odd report cannot price air.
    let cached = (tokens.cached + tokens.cache_write).min(tokens.input);
    let cache_worth = cached as f64 * rates.cache;
    let input_worth = (tokens.input - cached) as f64 * rates.input;
    let output_worth = tokens.output as f64 * rates.output;
    Some((cache_worth + input_worth + output_worth) / 1_000_000.0)
}

/// The tokens a bucket of a model holds, as the statistics gathered them.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Tokens {
    pub input: u64,
    /// Of `input`, those read from a cache.
    pub cached: u64,
    /// Of `input`, those written to a cache; the two parts are clamped
    /// together to fit `input`.
    pub cache_write: u64,
    pub output: u64,
}

/// What a model's tokens of an epoch minute were worth, at the first list
/// that prices it: the currency and the worth, `None` when none does.
pub(super) fn estimate(name: &str, minute: i64, tokens: Tokens) -> Option<(&'static str, f64)> {
    LISTS
        .iter()
        .find_map(|list| worth_of(list, name, minute, tokens).map(|worth| (list.currency, worth)))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// The UTC epoch minute whose Beijing time is `hour`:`minute` of its
    /// day.
    fn beijing(hour: i64, minute: i64) -> i64 {
        hour * HOUR_MINUTES + minute - DEEPSEEK.utc_offset_minutes
    }

    #[test]
    fn the_off_peak_spans_the_minutes_the_list_says() {
        let rates = |at| rates_at(&DEEPSEEK, &DEEPSEEK.models[0], at);
        assert_eq!(rates(beijing(0, 29)).input, 2.0, "0:29 is peak");
        assert_eq!(rates(beijing(0, 30)).input, 1.0, "0:30 turns off-peak");
        assert_eq!(rates(beijing(16, 29)).input, 1.0, "16:29 is off-peak");
        assert_eq!(rates(beijing(16, 30)).input, 2.0, "16:30 is peak again");
        assert_eq!(rates(beijing(23, 59)).input, 2.0);
        assert_eq!(rates(beijing(12, 0)).input, 1.0, "midday is off-peak");
    }

    #[test]
    fn every_minute_of_a_day_is_priced() {
        let entry = &DEEPSEEK.models[0];
        for minute in 0..24 * HOUR_MINUTES {
            let rates = rates_at(&DEEPSEEK, entry, beijing(0, 0) + minute);
            let off_peak = (30..16 * HOUR_MINUTES + 30).contains(&minute);
            assert_eq!(rates.input, if off_peak { 1.0 } else { 2.0 });
        }
    }

    #[test]
    fn a_minute_before_the_epoch_is_priced_in_its_own_day() {
        // The 480 minutes before the epoch are 0:00 to 7:59 of DeepSeek's
        // first day: the peak of 0:00 to 0:29, then the off-peak.
        for minute in -8 * HOUR_MINUTES..-8 * HOUR_MINUTES + 30 {
            let rates = rates_at(&DEEPSEEK, &DEEPSEEK.models[0], minute);
            assert_eq!(rates.input, 2.0, "minute {minute}");
        }
        for minute in -8 * HOUR_MINUTES + 30..0 {
            let rates = rates_at(&DEEPSEEK, &DEEPSEEK.models[0], minute);
            assert_eq!(rates.input, 1.0, "minute {minute}");
        }
    }

    #[test]
    fn the_cache_prices_cover_their_part_of_the_input() {
        // 1M in (0.2M cached, 0.1M written), 0.5M out, off-peak.
        let tokens = Tokens {
            input: 1_000_000,
            cached: 200_000,
            cache_write: 100_000,
            output: 500_000,
        };
        let (_, worth) = estimate("deepseek-chat", beijing(8, 0), tokens).expect("a priced model");
        // 0.7M plain input at 1, 0.3M of cache at 0.02, 0.5M out at 4.
        let wants = 0.7 * 1.0 + 0.3 * 0.02 + 0.5 * 4.0;
        assert!((worth - wants).abs() < 1e-9, "{worth} != {wants}");
    }

    #[test]
    fn a_cache_count_beyond_its_input_is_clamped() {
        let tokens = Tokens {
            input: 10,
            cached: 90,
            cache_write: 0,
            output: 0,
        };
        let (_, worth) = estimate("deepseek-chat", beijing(8, 0), tokens).expect("a priced model");
        let wants = 10.0 * 0.02 / 1_000_000.0;
        assert!((worth - wants).abs() < 1e-18, "{worth} != {wants}");
    }

    #[test]
    fn a_model_is_matched_with_or_without_a_vendor_prefix() {
        let tokens = Tokens {
            input: 1_000_000,
            ..Tokens::default()
        };
        let worth = |name| estimate(name, beijing(8, 0), tokens).map(|(_, worth)| worth);
        assert!((worth("deepseek-chat").unwrap() - 1.0).abs() < 1e-9);
        assert!((worth("deepseek/deepseek-chat").unwrap() - 1.0).abs() < 1e-9);
        assert!(worth("deepseek-chat-v3").is_none(), "a different model");
        assert!(worth("gpt-4o").is_none(), "no list prices it");
        assert!(worth("").is_none());
    }

    #[test]
    fn a_reasoner_costs_what_its_column_says() {
        let tokens = Tokens {
            input: 1_000_000,
            cached: 0,
            cache_write: 0,
            output: 1_000_000,
        };
        // Peak: 9 元 in, 27 元 out.
        let (_, worth) =
            estimate("deepseek-reasoner", beijing(20, 0), tokens).expect("a priced model");
        assert!((worth - 36.0).abs() < 1e-9, "{worth} != 36");
    }

    #[test]
    fn the_currency_is_the_lists_own() {
        let tokens = Tokens::default();
        let (currency, _) = estimate("deepseek-chat", 0, tokens).expect("a priced model");
        assert_eq!(currency, "cny");
    }
}
