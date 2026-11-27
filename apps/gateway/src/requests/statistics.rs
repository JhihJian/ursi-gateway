//! What the requests moved, worth and all: the usage of every
//! provider × model, a minute at a time for the last day, and since the
//! gateway began. The cost of a bucket is an estimate from the config's
//! price list ([`pricing`]), read out when the numbers are asked for;
//! the price a request itself was charged at is a different number and
//! stays in the log.
//!
//! The minutes sit on wall-clock minutes, so curves align with the
//! providers' series. A minute with no finished request has no point, and
//! reads as `null` rather than a fast zero.

use std::collections::HashMap;
use std::time::{Instant, SystemTime};

use parking_lot::Mutex;
use serde::Serialize;

use super::pricing::{self, PriceTable};
use super::record::{RequestRecord, rfc3339};

/// How many minutes the ledger holds: a day of them.
const DAY: usize = 24 * 60;

/// How many hours the coarse ledger holds: 30 days of them.
const HOURS_MAX: usize = 30 * 24;

/// How many provider × model rows the ledger keeps. A row a new model
/// evicts is the one idle longest; a gateway talking to more models than
/// this loses the least recent rows' minutes, and its totals keep all.
const MODELS_MAX: usize = 128;

/// The epoch minute now: a minute of wall-clock time, as the ledger and
/// the price list speak of minutes.
pub(crate) fn epoch_minute() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
        / 60
}

/// One minute of one series: the requests it finished and the tokens they
/// moved. `when` is the epoch minute the slot stands for; `EMPTY_WHEN`
/// says the slot is free, and its minute reads as no point.
#[derive(Debug, Clone, Copy)]
struct Slot {
    when: i64,
    requests: u32,
    errors: u32,
    input_tokens: u64,
    cached_input_tokens: u64,
    cache_write_input_tokens: u64,
    output_tokens: u64,
}

impl Slot {
    const EMPTY_WHEN: i64 = i64::MIN;

    fn empty(when: i64) -> Self {
        Self {
            when,
            requests: 0,
            errors: 0,
            input_tokens: 0,
            cached_input_tokens: 0,
            cache_write_input_tokens: 0,
            output_tokens: 0,
        }
    }

    /// Takes a finished request in. A failed one counts in `requests` and
    /// `errors`, and its tokens, when its provider reported any, too.
    fn hold(&mut self, record: &RequestRecord, failed: bool) {
        self.requests += 1;
        self.errors += u32::from(failed);
        if let Some(usage) = record.usage {
            self.input_tokens = self.input_tokens.saturating_add(usage.input_tokens);
            self.cached_input_tokens = self
                .cached_input_tokens
                .saturating_add(usage.cached_input_tokens);
            self.cache_write_input_tokens = self
                .cache_write_input_tokens
                .saturating_add(usage.cache_write_input_tokens);
            self.output_tokens = self.output_tokens.saturating_add(usage.output_tokens);
        }
    }
}

/// A day of [`Slot`]s, in a ring: a minute `when` writes the slot its
/// epoch minute names, displacing the day-old minute that held it.
#[derive(Debug)]
struct Ring {
    slots: Vec<Slot>,
}

impl Ring {
    fn new() -> Self {
        Self {
            slots: (0..DAY).map(|_| Slot::empty(Slot::EMPTY_WHEN)).collect(),
        }
    }

    /// The slot `when` writes, emptied of whatever day-old minute held it.
    fn slot_for(&mut self, when: i64) -> &mut Slot {
        let index = when.rem_euclid(DAY as i64) as usize;
        let slot = &mut self.slots[index];
        if slot.when != when {
            *slot = Slot::empty(when);
        }
        slot
    }

    /// The slot holding `when`, if this day still does.
    fn slot_at(&self, when: i64) -> Option<Slot> {
        let slot = self.slots[when.rem_euclid(DAY as i64) as usize];
        (slot.when == when).then_some(slot)
    }
}

/// A month of hour-long sums of the minute slots, in a ring. An hour
/// `when` (an epoch minute divisible by 60) fills as its minutes do: a
/// minute lands in the hour `when / 60` names, and each minute adds
/// itself into the hour its minute belongs to, in the units of minutes.
#[derive(Debug)]
struct HourRing {
    slots: Vec<Slot>,
}

impl HourRing {
    fn new() -> Self {
        Self {
            slots: (0..HOURS_MAX)
                .map(|_| Slot::empty(Slot::EMPTY_WHEN))
                .collect(),
        }
    }

    /// The slot the hour `when / 60` writes, emptied of whatever
    /// month-old hour held it.
    fn slot_for(&mut self, when: i64) -> &mut Slot {
        let hour = when / 60;
        let index = hour.rem_euclid(HOURS_MAX as i64) as usize;
        let slot = &mut self.slots[index];
        if slot.when != hour {
            *slot = Slot::empty(hour);
        }
        slot
    }

    /// The slot holding the hour `hour`, if this month still does.
    fn slot_at(&self, hour: i64) -> Option<Slot> {
        let slot = self.slots[hour.rem_euclid(HOURS_MAX as i64) as usize];
        (slot.when == hour).then_some(slot)
    }
}

/// Which provider and model a row counts.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ModelKey {
    provider: String,
    model: String,
}

/// A provider × model row: its day of minutes, its month of hours, and
/// the minute its last request finished, by which idle rows are evicted.
#[derive(Debug)]
struct Row {
    minutes: Ring,
    hours: HourRing,
    last: i64,
}

/// What a point of the series shows, as the API says it. `cost_estimated`
/// is the price list's worth of the minute's tokens, `None` for a model
/// no list prices.
#[derive(Debug, Clone, Serialize)]
pub struct UsagePoint {
    pub requests: u32,
    pub errors: u32,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
    pub cache_write_input_tokens: u64,
    pub cost_estimated: Option<f64>,
}

impl From<&Slot> for UsagePoint {
    fn from(slot: &Slot) -> Self {
        Self {
            requests: slot.requests,
            errors: slot.errors,
            input_tokens: slot.input_tokens,
            output_tokens: slot.output_tokens,
            cached_input_tokens: slot.cached_input_tokens,
            cache_write_input_tokens: slot.cache_write_input_tokens,
            cost_estimated: None,
        }
    }
}

/// One provider × model's series, with the sums of the window asked for.
#[derive(Debug, Serialize)]
pub struct ModelSeries {
    pub provider: String,
    pub model: String,
    pub requests: u32,
    pub errors: u32,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
    pub cache_write_input_tokens: u64,
    pub cost_estimated: Option<f64>,
    /// A point per minute of the window, oldest first; `null` for a
    /// minute without a finished request of this model.
    pub points: Vec<Option<UsagePoint>>,
}

/// What `GET /ui/api/statistics` answers.
#[derive(Debug, Serialize)]
pub struct StatisticsReport {
    pub minutes: u32,
    pub bucket_seconds: u64,
    /// How many minutes of wall-clock time one point sums: 1 for a
    /// minute-bucketed report, 60 once the window needs the hours.
    pub bucket_minutes: u32,
    /// When the oldest point began.
    pub from: String,
    /// How much of the window the gateway really covered: its age, or the
    /// window, whichever ends first.
    pub seconds: f64,
    /// The currency the estimates are of, the config's price list's.
    pub currency: String,
    /// Every request since the gateway began, its minutes gone.
    pub total: UsagePoint,
    /// All usage, a minute at a time, oldest first; `null` for a minute
    /// without a finished request.
    pub points: Vec<Option<UsagePoint>>,
    /// A row per provider × model the window knows, busiest last.
    pub models: Vec<ModelSeries>,
}

/// The ledger itself: the whole usage, and each provider × model's.
#[derive(Debug)]
pub struct Statistics {
    /// When the ledger began, for the coverage it can honestly claim.
    started: Instant,
    /// Every finished request, a minute at a time.
    all: Mutex<Ring>,
    /// Every finished request, an hour at a time, a month deep.
    all_hours: Mutex<HourRing>,
    /// Every request since the beginning, its minutes gone.
    total: Mutex<Slot>,
    /// Each provider × model's minutes.
    models: Mutex<HashMap<ModelKey, Row>>,
}

impl Default for Statistics {
    fn default() -> Self {
        Self::new()
    }
}

impl Statistics {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            all: Mutex::new(Ring::new()),
            all_hours: Mutex::new(HourRing::new()),
            total: Mutex::new(Slot::empty(Slot::EMPTY_WHEN)),
            models: Mutex::new(HashMap::new()),
        }
    }

    /// Takes a finished request in, in the minute it finished. A request
    /// with no provider or model counts in the whole but has no row: no
    /// one served it, or none was named.
    pub(super) fn note(&self, when: i64, record: &RequestRecord, failed: bool) {
        {
            let mut all = self.all.lock();
            all.slot_for(when).hold(record, failed);
        }
        {
            let mut all_hours = self.all_hours.lock();
            all_hours.slot_for(when).hold(record, failed);
        }
        {
            let mut total = self.total.lock();
            total.hold(record, failed);
        }
        let (Some(provider), Some(model)) = (&record.provider, &record.model) else {
            return;
        };
        let mut models = self.models.lock();
        let key = ModelKey {
            provider: provider.clone(),
            model: model.clone(),
        };
        if !models.contains_key(&key) && models.len() >= MODELS_MAX {
            let idle = models
                .iter()
                .min_by_key(|(_, row)| row.last)
                .map(|(key, _)| key.clone());
            if let Some(idle) = idle {
                let _ = &idle;
                models.remove(&idle);
            }
        }
        let row = models.entry(key).or_insert_with(|| Row {
            minutes: Ring::new(),
            hours: HourRing::new(),
            last: when,
        });
        row.last = row.last.max(when);
        row.minutes.slot_for(when).hold(record, failed);
        row.hours.slot_for(when).hold(record, failed);
    }

    /// The last `minutes` minutes, oldest first, with their sums per row
    /// and the usage since the beginning. A window of a day or less is a
    /// point per minute; a longer one is a point per hour, from the
    /// month of hour slots, still oldest first with the newest point the
    /// bucket now sits in. A request a clock set back dated lands in its
    /// own bucket, and shows when the window reaches it.
    pub fn report(&self, minutes: u32, prices: Option<&PriceTable>) -> StatisticsReport {
        let span = minutes as i64;
        let end = epoch_minute();
        if span > DAY as i64 {
            return self.hour_report(span, end, prices);
        }
        let start = end - (span - 1);
        let seconds = (self.started.elapsed().as_secs_f64()).min(minutes as f64 * 60.0);

        // The rows first, so the whole's cost of a minute can be theirs.
        let models = self.models.lock();
        let mut rows: Vec<ModelSeries> = Vec::with_capacity(models.len());
        // The estimated worth of each minute of the window, as its rows
        // priced it; a request with no row is in no minute's worth.
        let mut worth: HashMap<i64, f64> = HashMap::new();
        for (key, row) in models.iter() {
            let mut points: Vec<Option<UsagePoint>> = Vec::with_capacity(minutes as usize);
            let mut sums = UsagePoint {
                requests: 0,
                errors: 0,
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                cache_write_input_tokens: 0,
                cost_estimated: None,
            };
            for when in start..=end {
                let Some(slot) = row.minutes.slot_at(when) else {
                    points.push(None);
                    continue;
                };
                let mut point = UsagePoint::from(&slot);
                point.cost_estimated = prices.and_then(|prices| {
                    pricing::estimate(
                        prices,
                        &key.model,
                        when,
                        pricing::Tokens {
                            input: slot.input_tokens,
                            cached: slot.cached_input_tokens,
                            cache_write: slot.cache_write_input_tokens,
                            output: slot.output_tokens,
                        },
                    )
                    .map(|(_, worth)| worth)
                });
                sums.requests += point.requests;
                sums.errors += point.errors;
                sums.input_tokens += point.input_tokens;
                sums.output_tokens += point.output_tokens;
                sums.cached_input_tokens += point.cached_input_tokens;
                sums.cache_write_input_tokens += point.cache_write_input_tokens;
                if let Some(cost) = point.cost_estimated {
                    *sums.cost_estimated.get_or_insert(0.0) += cost;
                    *worth.entry(when).or_default() += cost;
                }
                points.push(Some(point));
            }
            // A row the window knows nothing of stays out of the table.
            if sums.requests == 0 {
                continue;
            }
            rows.push(ModelSeries {
                provider: key.provider.clone(),
                model: key.model.clone(),
                points,
                requests: sums.requests,
                errors: sums.errors,
                input_tokens: sums.input_tokens,
                output_tokens: sums.output_tokens,
                cached_input_tokens: sums.cached_input_tokens,
                cache_write_input_tokens: sums.cache_write_input_tokens,
                cost_estimated: sums.cost_estimated,
            });
        }
        rows.sort_by_key(|row| (row.requests, row.input_tokens + row.output_tokens));
        drop(models);
        let points: Vec<Option<UsagePoint>> = {
            let all = self.all.lock();
            (start..=end)
                .map(|when| {
                    let slot = all.slot_at(when)?;
                    let mut point = UsagePoint::from(&slot);
                    if let Some(&cost) = worth.get(&when) {
                        point.cost_estimated = Some(cost);
                    }
                    Some(point)
                })
                .collect()
        };

        StatisticsReport {
            minutes,
            bucket_seconds: 60,
            bucket_minutes: 1,
            from: rfc3339(
                SystemTime::UNIX_EPOCH + std::time::Duration::from_secs((start * 60) as u64),
            ),
            seconds,
            currency: prices.map_or_else(|| "cny".to_owned(), |p| p.currency.clone()),
            total: UsagePoint::from(&*self.total.lock()),
            points,
            models: rows,
        }
    }

    /// The hour-bucketed view of a window longer than a day: a point
    /// per hour, oldest first, each priced by its hour's rates. The
    /// window starts whole hours in, so every point but the last is a
    /// full hour; the last is the hour now, which has run only as far
    /// as it has, as the minute view's newest point does. `seconds`
    /// stays the honest cover of the whole window.
    fn hour_report(&self, span: i64, end: i64, prices: Option<&PriceTable>) -> StatisticsReport {
        let now_hour = end / 60;
        let last_hour = now_hour;
        let hours = (span / 60).clamp(1, HOURS_MAX as i64);
        let first_hour = last_hour - (hours - 1);
        let seconds = (self.started.elapsed().as_secs_f64()).min(span as f64 * 60.0);

        let models = self.models.lock();
        let mut rows: Vec<ModelSeries> = Vec::with_capacity(models.len());
        let mut worth: HashMap<i64, f64> = HashMap::new();
        for (key, row) in models.iter() {
            let mut points: Vec<Option<UsagePoint>> = Vec::with_capacity(hours as usize);
            let mut sums = UsagePoint {
                requests: 0,
                errors: 0,
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                cache_write_input_tokens: 0,
                cost_estimated: None,
            };
            for hour in first_hour..=last_hour {
                let Some(slot) = row.hours.slot_at(hour) else {
                    points.push(None);
                    continue;
                };
                let mut point = UsagePoint::from(&slot);
                point.cost_estimated = prices.and_then(|prices| {
                    pricing::estimate(
                        prices,
                        &key.model,
                        hour * 60,
                        pricing::Tokens {
                            input: slot.input_tokens,
                            cached: slot.cached_input_tokens,
                            cache_write: slot.cache_write_input_tokens,
                            output: slot.output_tokens,
                        },
                    )
                    .map(|(_, worth)| worth)
                });
                sums.requests += point.requests;
                sums.errors += point.errors;
                sums.input_tokens += point.input_tokens;
                sums.output_tokens += point.output_tokens;
                sums.cached_input_tokens += point.cached_input_tokens;
                sums.cache_write_input_tokens += point.cache_write_input_tokens;
                if let Some(cost) = point.cost_estimated {
                    *sums.cost_estimated.get_or_insert(0.0) += cost;
                    *worth.entry(hour).or_default() += cost;
                }
                points.push(Some(point));
            }
            if sums.requests == 0 {
                continue;
            }
            rows.push(ModelSeries {
                provider: key.provider.clone(),
                model: key.model.clone(),
                points,
                requests: sums.requests,
                errors: sums.errors,
                input_tokens: sums.input_tokens,
                output_tokens: sums.output_tokens,
                cached_input_tokens: sums.cached_input_tokens,
                cache_write_input_tokens: sums.cache_write_input_tokens,
                cost_estimated: sums.cost_estimated,
            });
        }
        rows.sort_by_key(|row| (row.requests, row.input_tokens + row.output_tokens));
        drop(models);
        let points: Vec<Option<UsagePoint>> = {
            let all = self.all_hours.lock();
            (first_hour..=last_hour)
                .map(|hour| {
                    let slot = all.slot_at(hour)?;
                    let mut point = UsagePoint::from(&slot);
                    if let Some(&cost) = worth.get(&hour) {
                        point.cost_estimated = Some(cost);
                    }
                    Some(point)
                })
                .collect()
        };

        StatisticsReport {
            minutes: span as u32,
            bucket_seconds: 3600,
            bucket_minutes: 60,
            from: rfc3339(
                SystemTime::UNIX_EPOCH + std::time::Duration::from_secs((first_hour * 3600) as u64),
            ),
            seconds,
            currency: prices.map_or_else(|| "cny".to_owned(), |p| p.currency.clone()),
            total: UsagePoint::from(&*self.total.lock()),
            points,
            models: rows,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::requests::record::Usage;

    /// A record of `provider` × `model` that moved `input` in and `output`
    /// out.
    fn record(
        provider: Option<&str>,
        model: Option<&str>,
        input: u64,
        output: u64,
    ) -> RequestRecord {
        RequestRecord {
            id: String::new(),
            started_at: String::new(),
            method: String::new(),
            path: String::new(),
            headers: None,
            format: None,
            kind: None,
            model: model.map(str::to_owned),
            provider: provider.map(str::to_owned),
            client: None,
            status: Some(200),
            duration_ms: None,
            ttfb_ms: None,
            stream: false,
            usage: (input + output > 0).then_some(Usage {
                input_tokens: input,
                output_tokens: output,
                cached_input_tokens: 0,
                cache_write_input_tokens: 0,
                seconds: None,
            }),
            cost: None,
            steps: Vec::new(),
            error: None,
        }
    }

    /// DeepSeek's published list, as the config's `[pricing]` writes
    /// it: prices in 元 per million tokens, its clock Beijing's, the
    /// minutes 0:30 to 16:30 of its day off-peak and the rest peak.
    fn prices() -> PriceTable {
        let pricing: crate::config::PricingConfig = toml::from_str(
            r#"
            currency = "cny"
            utc_offset = 8.0

            [models.deepseek-chat]
            input = 2.0
            output = 8.0
            cached_input = 0.04
            cache_write = 0.04

            [models.deepseek-chat.off_peak_rates]
            input = 1.0
            output = 4.0
            cached_input = 0.02
            cache_write = 0.02

            [[models.deepseek-chat.off_peak]]
            from = "0:30"
            to = "16:30"

            [models.deepseek-reasoner]
            input = 9.0
            output = 27.0
            cached_input = 0.3
            cache_write = 0.3

            [models.deepseek-reasoner.off_peak_rates]
            input = 4.5
            output = 13.5
            cached_input = 0.15
            cache_write = 0.15

            [[models.deepseek-reasoner.off_peak]]
            from = "0:30"
            to = "16:30"
            "#,
        )
        .unwrap();
        PriceTable::of_config(&pricing).unwrap()
    }

    #[test]
    fn a_minute_without_requests_reads_as_null() {
        let stats = Statistics::new();
        let now = epoch_minute();
        stats.note(
            now,
            &record(Some("ds"), Some("deepseek-chat"), 10, 10),
            false,
        );
        stats.note(
            now,
            &record(Some("ds"), Some("deepseek-chat"), 10, 10),
            false,
        );
        let report = stats.report(5, Some(&prices()));
        assert_eq!(report.points.len(), 5);
        assert!(report.points[0].is_none(), "four minutes ago");
        assert!(report.points[3].is_none(), "the minute before");
        assert_eq!(report.points[4].as_ref().unwrap().requests, 2);
    }

    #[test]
    fn the_newest_point_is_the_minute_now() {
        let stats = Statistics::new();
        let now = epoch_minute();
        stats.note(
            now - 3,
            &record(Some("ds"), Some("deepseek-chat"), 1, 1),
            false,
        );
        let report = stats.report(10, Some(&prices()));
        assert_eq!(report.points.len(), 10);
        assert!(
            report.points[6]
                .as_ref()
                .is_some_and(|p| p.input_tokens == 1),
            "the minute now - 3"
        );
        assert!(report.points[7].is_none());
        assert!(
            report.points[9].is_none(),
            "nothing finished this minute yet"
        );
    }

    #[test]
    fn a_clock_set_back_writes_as_it_dated() {
        let stats = Statistics::new();
        let now = epoch_minute();
        stats.note(now, &record(Some("ds"), Some("deepseek-chat"), 7, 0), false);
        // A request that says it finished a minute ago lands there; the
        // window of a few minutes still reaches it.
        stats.note(
            now - 1,
            &record(Some("ds"), Some("deepseek-chat"), 3, 0),
            false,
        );
        let report = stats.report(2, Some(&prices()));
        assert_eq!(report.points[0].as_ref().unwrap().input_tokens, 3);
        assert_eq!(report.points[1].as_ref().unwrap().input_tokens, 7);
    }

    #[test]
    fn a_request_without_a_row_still_counts_in_the_whole() {
        let stats = Statistics::new();
        stats.note(epoch_minute(), &record(None, None, 100, 50), false);
        let report = stats.report(1, Some(&prices()));
        let point = report.points[0].as_ref().unwrap();
        assert_eq!(point.input_tokens, 100);
        assert_eq!(point.output_tokens, 50);
        assert!(report.models.is_empty(), "no one served it");
        assert_eq!(report.total.input_tokens, 100);
    }

    #[test]
    fn a_failed_request_counts_but_a_success_without_usage_moved_nothing() {
        let stats = Statistics::new();
        let mut failed = record(Some("ds"), Some("deepseek-chat"), 0, 0);
        failed.status = Some(500);
        failed.error = Some("upstream".to_owned());
        stats.note(epoch_minute(), &failed, true);
        stats.note(
            epoch_minute(),
            &record(Some("ds"), Some("deepseek-chat"), 0, 0),
            false,
        );
        let report = stats.report(1, Some(&prices()));
        let point = report.points[0].as_ref().unwrap();
        assert_eq!((point.requests, point.errors), (2, 1));
        assert_eq!(point.input_tokens, 0);
    }

    #[test]
    fn rows_sums_are_of_the_window_only() {
        let stats = Statistics::new();
        stats.note(
            epoch_minute() - DAY as i64,
            &record(Some("ds"), Some("deepseek-chat"), 500, 0),
            false,
        );
        stats.note(
            epoch_minute(),
            &record(Some("ds"), Some("deepseek-chat"), 300, 0),
            false,
        );
        let report = stats.report(2, Some(&prices()));
        let [row] = &report.models[..] else {
            panic!("one row");
        };
        assert_eq!(row.requests, 1);
        assert_eq!(row.input_tokens, 300);
        assert_eq!(report.total.input_tokens, 800);
    }

    #[test]
    fn rows_the_window_knows_nothing_of_stay_out() {
        let stats = Statistics::new();
        stats.note(
            epoch_minute() - DAY as i64,
            &record(Some("ds"), Some("deepseek-chat"), 1, 1),
            false,
        );
        let report = stats.report(2, Some(&prices()));
        assert!(report.models.is_empty(), "its minute is out of the window");
        assert_eq!(report.points.len(), 2);
    }

    #[test]
    fn rows_are_named_by_provider_and_model() {
        let stats = Statistics::new();
        let now = epoch_minute();
        stats.note(now, &record(Some("ds"), Some("deepseek-chat"), 1, 0), false);
        stats.note(
            now,
            &record(Some("ds"), Some("deepseek-reasoner"), 1, 0),
            false,
        );
        stats.note(
            now,
            &record(Some("openai"), Some("deepseek-chat"), 1, 0),
            false,
        );
        let report = stats.report(1, Some(&prices()));
        let mut names: Vec<_> = report
            .models
            .iter()
            .map(|r| (r.provider.as_str(), r.model.as_str()))
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                ("ds", "deepseek-chat"),
                ("ds", "deepseek-reasoner"),
                ("openai", "deepseek-chat"),
            ]
        );
    }

    #[test]
    fn a_day_old_minute_is_displaced_by_its_namesake() {
        let stats = Statistics::new();
        let now = epoch_minute();
        stats.note(
            now,
            &record(Some("ds"), Some("deepseek-chat"), 10, 0),
            false,
        );
        stats.note(
            now - DAY as i64,
            &record(Some("ds"), Some("deepseek-chat"), 20, 0),
            false,
        );
        // One ring: the later, day-old write displaced the minute now,
        // its slot's namesake a day away.
        let report = stats.report(DAY as u32, Some(&prices()));
        assert!(report.points[0].is_none(), "nothing else a day ago");
        assert!(
            report.points.last().unwrap().is_none(),
            "the minute now was displaced by the day-old write"
        );
        assert_eq!(report.total.input_tokens, 30, "the whole keeps both");
    }

    #[test]
    fn rows_beyond_the_cap_lose_their_idlest() {
        let stats = Statistics::new();
        let alphabet: Vec<String> = (0..MODELS_MAX + 1).map(|i| format!("model-{i}")).collect();
        for (i, model) in alphabet.iter().enumerate() {
            stats.note(
                epoch_minute() + i as i64,
                &record(Some("ds"), Some(model), 1, 0),
                false,
            );
        }
        // The idlest row is model-0; a new model evicts it.
        stats.note(
            epoch_minute() + MODELS_MAX as i64,
            &record(Some("ds"), Some("one-more"), 1, 0),
            false,
        );
        let models = stats.models.lock();
        assert_eq!(models.len(), MODELS_MAX);
        assert!(!models.contains_key(&ModelKey {
            provider: "ds".into(),
            model: "model-0".into(),
        }));
        assert!(models.contains_key(&ModelKey {
            provider: "ds".into(),
            model: "one-more".into(),
        }));
    }

    #[test]
    fn the_whole_sums_its_lifetime() {
        let stats = Statistics::new();
        for i in 0..(DAY as i64 * 2) {
            stats.note(
                epoch_minute() - DAY as i64 + i,
                &record(Some("ds"), Some("deepseek-chat"), 1, 1),
                false,
            );
        }
        let report = stats.report(1, Some(&prices()));
        assert_eq!(report.total.requests, DAY as u32 * 2);
        assert_eq!(report.total.input_tokens, DAY as u64 * 2);
    }

    #[test]
    fn a_priced_minute_says_what_it_was_worth() {
        let stats = Statistics::new();
        stats.note(
            epoch_minute(),
            &record(Some("ds"), Some("deepseek-chat"), 1_000_000, 0),
            false,
        );
        let report = stats.report(1, Some(&prices()));
        let cost = report.points[0].as_ref().unwrap().cost_estimated.unwrap();
        // Whatever hour it is, a million input tokens are the model's
        // off-peak or its peak price: 1 元 or 2.
        assert!([1.0, 2.0].contains(&cost), "{cost}");
        let [row] = &report.models[..] else {
            panic!("one row")
        };
        assert_eq!(row.cost_estimated, Some(cost));
        assert_eq!(report.currency, "cny");
    }

    #[test]
    fn an_unconfigured_list_prices_nothing_and_names_the_yuan() {
        let stats = Statistics::new();
        stats.note(
            epoch_minute(),
            &record(Some("ds"), Some("deepseek-chat"), 1_000_000, 0),
            false,
        );
        let report = stats.report(1, None);
        let point = report.points[0].as_ref().unwrap();
        assert_eq!(point.cost_estimated, None);
        assert_eq!(report.currency, "cny");
    }

    #[test]
    fn an_unpriced_models_minutes_cost_nothing() {
        let stats = Statistics::new();
        stats.note(
            epoch_minute(),
            &record(Some("x"), Some("gpt-4o"), 1_000_000, 0),
            false,
        );
        let report = stats.report(1, Some(&prices()));
        let point = report.points[0].as_ref().unwrap();
        assert_eq!(point.cost_estimated, None);
        let [row] = &report.models[..] else {
            panic!("one row")
        };
        assert_eq!(row.cost_estimated, None);
    }

    #[test]
    fn a_rows_cost_and_the_wholes_agree() {
        let stats = Statistics::new();
        let now = epoch_minute();
        stats.note(
            now,
            &record(Some("ds"), Some("deepseek-chat"), 1_000_000, 0),
            false,
        );
        stats.note(
            now,
            &record(Some("ds"), Some("deepseek-reasoner"), 1_000_000, 0),
            false,
        );
        stats.note(
            now + 1,
            &record(Some("ds"), Some("deepseek-chat"), 500_000, 0),
            false,
        );
        let report = stats.report(2, Some(&prices()));
        let whole: f64 = report
            .points
            .iter()
            .flatten()
            .filter_map(|p| p.cost_estimated)
            .sum();
        let rows: f64 = report.models.iter().filter_map(|r| r.cost_estimated).sum();
        assert!((whole - rows).abs() < 1e-9, "{whole} != {rows}");
    }

    #[test]
    fn a_window_over_a_day_is_hour_buckets() {
        let stats = Statistics::new();
        let now = epoch_minute();
        // Anchored to whole hours: one request in each of the two hours
        // before this one, and one in the hour now, which has run only
        // as far as it has.
        let this_hour = now / 60 * 60;
        stats.note(
            this_hour - 120,
            &record(Some("ds"), Some("deepseek-chat"), 10, 0),
            false,
        );
        stats.note(
            this_hour - 60,
            &record(Some("ds"), Some("deepseek-chat"), 5, 0),
            false,
        );
        stats.note(now, &record(Some("ds"), Some("deepseek-chat"), 3, 0), false);
        let report = stats.report(7 * 24 * 60, Some(&prices()));
        assert_eq!(report.bucket_minutes, 60);
        assert_eq!(report.bucket_seconds, 3600);
        let points = report.points.as_slice();
        assert_eq!(points.len(), 7 * 24, "a point an hour for a week");
        assert_eq!(points[points.len() - 3].as_ref().unwrap().input_tokens, 10);
        assert_eq!(points[points.len() - 2].as_ref().unwrap().input_tokens, 5);
        assert_eq!(
            points.last().unwrap().as_ref().unwrap().input_tokens,
            3,
            "the hour now shows what has run so far"
        );
        let [row] = &report.models[..] else {
            panic!("one row")
        };
        assert_eq!(row.requests, 3, "the row sums every hour of the window");
        assert_eq!(row.input_tokens, 18);
        assert_eq!(report.total.input_tokens, 18);
    }

    #[test]
    fn an_hour_bucket_prices_by_its_hour() {
        let stats = Statistics::new();
        let now = epoch_minute();
        let last_hour = now / 60 * 60 - 60;
        stats.note(
            last_hour,
            &record(Some("ds"), Some("deepseek-chat"), 1_000_000, 0),
            false,
        );
        let report = stats.report(3 * 24 * 60, Some(&prices()));
        // The full hour before this one prices at one rate, whole.
        let cost = report.points[report.points.len() - 2]
            .as_ref()
            .unwrap()
            .cost_estimated;
        // A full hour earlier is often the other rate; whatever it is,
        // the hour's million input tokens price at one rate, whole.
        assert!(cost.is_some_and(|c| [1.0, 2.0].contains(&c)), "{cost:?}");
    }

    #[test]
    fn a_window_over_a_month_is_cut_to_the_hours_there_are() {
        let stats = Statistics::new();
        stats.note(
            epoch_minute(),
            &record(Some("ds"), Some("deepseek-chat"), 1, 0),
            false,
        );
        let report = stats.report(10 * 24 * 60, Some(&prices()));
        assert_eq!(report.bucket_minutes, 60);
        assert_eq!(report.points.as_slice().len(), 10 * 24, "ten days of hours");
        let report = stats.report(60 * 24 * 60, Some(&prices()));
        assert_eq!(
            report.points.as_slice().len(),
            HOURS_MAX,
            "a month is all the ledger has"
        );
    }
}
