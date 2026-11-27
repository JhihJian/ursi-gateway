//! What a provider's kept requests say about a window: the latency and rate
//! of its calls, and the conditions they ran under.

use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime};

use serde::Serialize;

use super::log::Entry;
use super::record::Usage;

/// How far back the provider metrics look, unless the kept requests end
/// their coverage sooner.
pub const WINDOW: Duration = Duration::from_secs(300);

/// How much of a provider's history one point of its series covers.
pub const BUCKET: Duration = Duration::from_secs(60);

/// One kept request, as the metrics take it in.
#[derive(Debug, Clone)]
pub(super) struct Sample {
    pub provider: String,
    /// When it reached the gateway.
    pub started: Instant,
    /// The provider calls it made: its own, and each tool loop step's.
    pub calls: u32,
    /// Its tool loop steps: the model calls after the first.
    pub steps: u32,
    /// What those steps took, together.
    pub steps_ms: u64,
    /// What those steps were sent, together.
    pub steps_input_tokens: u64,
    pub status: Option<u16>,
    /// Whether it failed: an error, or a refusal at its head.
    pub failed: bool,
    pub stream: bool,
    pub duration_ms: Option<u64>,
    pub ttfb_ms: Option<u64>,
    pub usage: Option<Usage>,
}

impl Sample {
    /// The request `entry` holds, or `None` if no provider served it.
    pub(super) fn of(entry: &Entry) -> Option<Self> {
        let record = entry.record();
        let provider = record.provider.clone()?;
        let steps = record.steps.len().try_into().unwrap_or(u32::MAX);
        let (steps_ms, steps_input_tokens) = record.steps.iter().fold((0, 0), |(ms, tokens), s| {
            (ms + s.duration_ms, tokens + s.input_tokens)
        });
        Some(Self {
            provider,
            started: entry.started(),
            calls: entry.calls(),
            steps,
            steps_ms,
            steps_input_tokens,
            status: record.status,
            failed: record.error.is_some() || record.status.is_some_and(|s| s >= 400),
            stream: record.stream,
            duration_ms: record.duration_ms,
            ttfb_ms: record.ttfb_ms,
            usage: record.usage,
        })
    }
}

/// What the window says of every provider in it.
#[derive(Debug, Clone, Default)]
pub struct Metrics {
    /// How many seconds the numbers cover: the window, the gateway's age or
    /// its kept requests, whichever ends first.
    pub seconds: f64,
    /// Whether the kept requests, not the window, ended the coverage.
    pub capped: bool,
    pub providers: HashMap<String, Stats>,
}

impl Metrics {
    /// What the window says of `provider`, or zeros and `None` without a
    /// request of it.
    pub fn stats(&self, provider: &str) -> Stats {
        self.providers.get(provider).copied().unwrap_or_default()
    }
}

/// A provider's numbers over the window.
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct Stats {
    pub requests: u64,
    pub errors: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Mean milliseconds to the first streamed byte; `None` without a
    /// sample.
    pub ttft_ms: Option<f64>,
    /// Mean milliseconds per output token after the first; `None` without a
    /// sample.
    pub tpot_ms: Option<f64>,
    /// Output tokens per second over the window; `None` without coverage.
    pub throughput_tps: Option<f64>,
    /// Mean calls in flight over the window; `None` without coverage.
    pub concurrency: Option<f64>,
    /// The share of input tokens read from the provider's cache; `None`
    /// without input tokens.
    pub cache_hit_rate: Option<f64>,
    /// Mean input tokens per call; `None` without a call.
    pub context_tokens: Option<f64>,
    /// The calls whose first streamed byte was timed: the TTFT samples.
    pub ttft_samples: u64,
    /// The calls whose tokens after the first were timed: the TPOT samples.
    pub tpot_samples: u64,
    /// The requests the measures left out: more provider calls than model
    /// calls, as a fallback or a hedge makes.
    pub unattributed: u64,
}

/// Sums of `samples` that started at most `window` ago and at most `uptime`
/// ago, with `full` saying whether the kept requests took all the log holds.
pub(super) fn summarize(
    samples: &[Sample],
    window: Duration,
    uptime: Duration,
    full: bool,
) -> Metrics {
    let now = Instant::now();
    let oldest = samples
        .iter()
        .map(|s| now.saturating_duration_since(s.started))
        .max()
        .unwrap_or_default();
    // The numbers reach back a window, or the gateway's whole life. Once
    // the kept requests fill the log, they reach back only to their oldest.
    let reach = window.min(uptime);
    let capped = full && oldest < reach;
    // A millimetre past the oldest request, so its own edge falls inside
    // rather than on the exclusive bound.
    let covered = if capped {
        oldest.saturating_add(Duration::from_millis(1)).min(reach)
    } else {
        reach
    };
    let mut metrics = bucket(samples, now, Span::ending_now(covered), covered);
    metrics.capped = capped;
    metrics
}

/// The ages one point covers: from its older edge (exclusive) to its newer.
#[derive(Debug, Clone, Copy)]
struct Span {
    from: Duration,
    to: Duration,
}

impl Span {
    /// The ages of everything that began recently enough to fall in it.
    fn ending_now(from: Duration) -> Self {
        Self {
            from,
            to: Duration::ZERO,
        }
    }

    /// Whether a call that started `age` ago began in it.
    fn holds(&self, age: Duration) -> bool {
        age >= self.to && age < self.from
    }

    /// How much of the time between `began` and `ended` ages falls in it.
    fn overlap(&self, began: Duration, ended: Duration) -> Duration {
        began.min(self.from).saturating_sub(ended.max(self.to))
    }
}

/// How far back the series looks, and how far into the current wall-clock
/// minute it has run.
#[derive(Debug, Clone, Copy)]
pub(super) struct Points {
    /// One point a minute, the newest one being the minute now.
    pub count: u32,
    /// How long the gateway has served.
    pub uptime: Duration,
    /// Whether the kept requests are all the log holds: past their oldest,
    /// nothing is known rather than idle.
    pub full: bool,
    /// How long ago the wall-clock minute began, so points sit on minutes
    /// rather than sliding with the moment they were read.
    pub offset: Duration,
}

/// `Points` of [`BUCKET`] each, oldest first: what each provider's calls did
/// in every minute the gateway covered.
pub(super) fn series(samples: &[Sample], points: Points) -> Vec<Metrics> {
    let now = Instant::now();
    // What the gateway really covered: its own life, and the requests it
    // still holds, whichever ends first.
    let oldest = samples
        .iter()
        .map(|s| now.saturating_duration_since(s.started))
        .max()
        .unwrap_or_default();
    let reach = if points.full {
        points
            .uptime
            .min(oldest.saturating_add(Duration::from_millis(1)))
    } else {
        points.uptime
    };
    (0..points.count)
        .rev()
        .map(|i| {
            // The newest point is the minute now, which began `offset` ago.
            let from = points.offset + BUCKET * i;
            let to = match i {
                0 => Duration::ZERO,
                _ => points.offset + BUCKET * (i - 1),
            };
            let span = Span { from, to };
            // A minute the gateway spent partly stopped, or before it began,
            // holds only the part it really covered.
            let covered = from.min(reach).saturating_sub(to);
            bucket(samples, now, span, covered)
        })
        .collect()
}

/// How long ago the wall-clock minute began, so points sit on minutes.
pub(super) fn minute_offset() -> Duration {
    let since_epoch = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    Duration::from_millis((since_epoch.as_millis() % 60_000) as u64)
}

/// What `samples` say over `span`, whose real coverage was `covered`.
fn bucket(samples: &[Sample], now: Instant, span: Span, covered: Duration) -> Metrics {
    let millis = |d: Duration| d.as_millis().try_into().unwrap_or(u64::MAX);
    // A tenth of a second is enough to say how much time a point holds.
    let seconds = (covered.as_secs_f64() * 10.0).round() / 10.0;
    let mut accs: HashMap<&str, Acc> = HashMap::new();
    for sample in samples {
        let age = now.saturating_duration_since(sample.started);
        let held = match busy_of(sample, age) {
            Some((began, ended)) => millis(span.overlap(began, ended)),
            None => 0,
        };
        if !span.holds(age) {
            // A call that began before the point may still hold the
            // provider through it, and a slot is all it adds here.
            if held > 0 {
                accs.entry(&sample.provider).or_default().busy_ms += held;
            }
            continue;
        }
        accs.entry(&sample.provider).or_default().add(sample, held);
    }
    Metrics {
        seconds,
        capped: false,
        providers: (accs.into_iter())
            .map(|(provider, acc)| (provider.to_owned(), acc.stats(seconds)))
            .collect(),
    }
}

/// One provider's running sums.
#[derive(Debug, Default)]
struct Acc {
    requests: u64,
    errors: u64,
    busy_ms: u64,
    input_tokens: u64,
    cached_input_tokens: u64,
    output_tokens: u64,
    /// Calls that reported a usage, and what they were sent together.
    calls: u64,
    context_tokens: u64,
    ttft_ms: u64,
    ttft_samples: u64,
    decode_ms: u64,
    decode_tokens: u64,
    tpot_samples: u64,
    unattributed: u64,
}

/// When a call held its provider, as the ages it began and ended at: a
/// session holds nothing, and a loop's time is its steps' rather than its
/// tools'.
fn busy_of(sample: &Sample, age: Duration) -> Option<(Duration, Duration)> {
    if sample.status == Some(101) {
        return None;
    }
    match sample.duration_ms {
        // Still in flight: it has held a slot since it began.
        None => Some((age, Duration::ZERO)),
        // The loop's steps run from the request's own start, then its tools.
        Some(duration) if sample.steps > 0 => {
            let began = age.saturating_sub(Duration::from_millis(duration));
            Some((began + Duration::from_millis(sample.steps_ms), began))
        }
        Some(ms) => Some((age, age.saturating_sub(Duration::from_millis(ms)))),
    }
}

impl Acc {
    /// Adds `sample`, which held its provider for `held` milliseconds of
    /// this point.
    fn add(&mut self, sample: &Sample, held: u64) {
        self.busy_ms = self.busy_ms.saturating_add(held);
        // A request still in flight has held a slot, not been served.
        if sample.duration_ms.is_none() {
            return;
        }
        self.requests += 1;
        if sample.failed {
            self.errors += 1;
        }
        // A session's `101` opens a stream; its duration is the session's,
        // not a call's, and its usage the sum of the session's requests.
        if sample.status == Some(101) {
            return;
        }
        if sample.failed {
            return;
        }
        // A tool loop makes one call per step and reports each; one call of
        // its own, no step. Any other count means a fallback, a hedge or a
        // retry: the request's provider is the last one called, not the one
        // its answer came from.
        if sample.calls != sample.steps.max(1) {
            self.unattributed += 1;
            return;
        }
        let Some(usage) = sample.usage else {
            return;
        };
        // A transcription bills seconds, not tokens.
        if usage.seconds.is_some() {
            return;
        }
        self.input_tokens = self.input_tokens.saturating_add(usage.input_tokens);
        self.cached_input_tokens = self
            .cached_input_tokens
            .saturating_add(usage.cached_input_tokens.min(usage.input_tokens));
        self.output_tokens = self.output_tokens.saturating_add(usage.output_tokens);
        match sample.steps {
            0 => {
                self.calls += 1;
                self.context_tokens = self.context_tokens.saturating_add(usage.input_tokens);
            }
            steps => {
                self.calls += u64::from(steps);
                self.context_tokens = self
                    .context_tokens
                    .saturating_add(sample.steps_input_tokens);
            }
        }
        let duration = sample.duration_ms.unwrap_or_default();
        // Only one call's own stream has a first token and a decode window
        // after it; a loop's steps are not timed apart.
        let (Some(ttfb), true) = (sample.ttfb_ms, sample.steps == 0 && sample.calls == 1) else {
            return;
        };
        if !sample.stream || ttfb == 0 || ttfb >= duration || usage.output_tokens == 0 {
            return;
        }
        self.ttft_ms = self.ttft_ms.saturating_add(ttfb);
        self.ttft_samples += 1;
        if usage.output_tokens < 2 {
            return;
        }
        self.decode_ms = self.decode_ms.saturating_add(duration - ttfb);
        self.decode_tokens = self.decode_tokens.saturating_add(usage.output_tokens - 1);
        self.tpot_samples += 1;
    }

    fn stats(&self, seconds: f64) -> Stats {
        let per_second = |tokens: u64| (seconds > 0.0).then(|| tokens as f64 / seconds);
        Stats {
            requests: self.requests,
            errors: self.errors,
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            ttft_ms: (self.ttft_samples > 0)
                .then(|| self.ttft_ms as f64 / self.ttft_samples as f64),
            tpot_ms: (self.decode_tokens > 0)
                .then(|| self.decode_ms as f64 / self.decode_tokens as f64),
            throughput_tps: per_second(self.output_tokens),
            concurrency: (seconds > 0.0).then(|| self.busy_ms as f64 / seconds / 1_000.0),
            cache_hit_rate: (self.input_tokens > 0)
                .then(|| self.cached_input_tokens as f64 / self.input_tokens as f64),
            context_tokens: (self.calls > 0)
                .then(|| self.context_tokens as f64 / self.calls as f64),
            ttft_samples: self.ttft_samples,
            tpot_samples: self.tpot_samples,
            unattributed: self.unattributed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: Duration = Duration::from_secs(1_000);

    fn sample(provider: &str, started_ms_ago: u64) -> Sample {
        Sample {
            provider: provider.into(),
            started: Instant::now() - Duration::from_millis(started_ms_ago),
            calls: 1,
            steps: 0,
            steps_ms: 0,
            steps_input_tokens: 0,
            status: Some(200),
            failed: false,
            stream: true,
            duration_ms: Some(812),
            ttfb_ms: Some(230),
            usage: Some(Usage {
                input_tokens: 12,
                output_tokens: 40,
                cached_input_tokens: 0,
                cache_write_input_tokens: 0,
                seconds: None,
            }),
        }
    }

    fn sums(samples: &[Sample]) -> Metrics {
        let window = Duration::from_secs(300);
        summarize(samples, window, NOW, false)
    }

    /// `got` is `want`, within the microseconds between building a sample
    /// and summing it.
    #[track_caller]
    fn close(got: Option<f64>, want: f64) {
        let got = got.expect("a value");
        assert!((got - want).abs() <= want.abs() * 1e-3, "{got} != {want}");
    }

    #[test]
    fn a_streams_ttft_tpot_and_throughput() {
        let mut first = sample("openai", 10_000);
        first.usage = Some(Usage {
            input_tokens: 12,
            output_tokens: 40,
            cached_input_tokens: 0,
            cache_write_input_tokens: 0,
            seconds: None,
        });
        let mut second = sample("openai", 5_000);
        second.ttfb_ms = Some(120);
        second.duration_ms = Some(620);
        second.usage = Some(Usage {
            input_tokens: 8,
            output_tokens: 20,
            cached_input_tokens: 4,
            cache_write_input_tokens: 0,
            seconds: None,
        });
        let metrics = sums(&[first, second]);
        let stats = metrics.stats("openai");
        assert_eq!(stats.requests, 2);
        assert_eq!(stats.ttft_samples, 2);
        assert_eq!(stats.ttft_ms, Some((230.0 + 120.0) / 2.0));
        // 582 ms for 39 tokens after the first, 500 ms for 19.
        assert_eq!(stats.tpot_ms, Some(1_082.0 / 58.0));
        // 60 tokens over the 300-second window.
        assert_eq!(metrics.seconds, 300.0);
        close(stats.throughput_tps, 60.0 / 300.0);
        // 812 + 620 ms in flight over those 300 seconds.
        close(stats.concurrency, 1.432 / 300.0);
        assert_eq!(stats.cache_hit_rate, Some(4.0 / 20.0));
        assert_eq!(stats.context_tokens, Some(10.0));
    }

    #[test]
    fn a_whole_body_answer_has_no_first_token_and_a_short_answer_no_tpot() {
        let mut whole = sample("openai", 1_000);
        whole.stream = false;
        whole.ttfb_ms = None;
        let mut one = sample("openai", 2_000);
        one.usage = Some(Usage {
            input_tokens: 5,
            output_tokens: 1,
            cached_input_tokens: 0,
            cache_write_input_tokens: 0,
            seconds: None,
        });
        let stats = sums(&[whole, one]).stats("openai");
        assert_eq!(stats.requests, 2);
        // The whole-body answer has no first token; the one-token answer
        // has a first token and no token after it.
        assert_eq!(stats.ttft_ms, Some(230.0));
        assert_eq!(stats.tpot_ms, None);
        close(stats.throughput_tps, 41.0 / 300.0);
        assert_eq!(stats.context_tokens, Some(8.5));
    }

    #[test]
    fn a_tool_loop_is_busy_by_its_steps_and_its_context_by_call() {
        // Two calls to the model, each reported as a step.
        let mut looped = sample("openai", 3_000);
        looped.calls = 2;
        looped.steps = 2;
        looped.steps_ms = 700;
        looped.steps_input_tokens = 100;
        looped.duration_ms = Some(2_400);
        looped.usage = Some(Usage {
            input_tokens: 50,
            output_tokens: 10,
            cached_input_tokens: 0,
            cache_write_input_tokens: 0,
            seconds: None,
        });
        let stats = sums(&[looped]).stats("openai");
        // The loop's first token is not its first step's.
        assert_eq!(stats.ttft_ms, None);
        assert_eq!(stats.tpot_ms, None);
        close(stats.throughput_tps, 10.0 / 300.0);
        close(stats.concurrency, 0.7 / 300.0);
        // 100 tokens for 2 calls, not the client's 50 for one.
        assert_eq!(stats.context_tokens, Some(50.0));
    }

    #[test]
    fn a_loop_whose_step_retried_is_unattributed() {
        let mut retried = sample("openai", 3_000);
        retried.calls = 3;
        retried.steps = 2;
        retried.steps_ms = 700;
        retried.steps_input_tokens = 100;
        let stats = sums(&[retried]).stats("openai");
        assert_eq!(stats.unattributed, 1);
        assert_eq!(stats.input_tokens, 0);
        assert_eq!(stats.context_tokens, None);
    }

    #[test]
    fn a_fallback_is_unattributed_and_a_failure_only_counts() {
        let mut fallback = sample("openai", 4_000);
        fallback.calls = 2;
        let mut failed = sample("openai", 5_000);
        failed.status = Some(500);
        failed.failed = true;
        let stats = sums(&[fallback, failed]).stats("openai");
        assert_eq!(stats.requests, 2);
        assert_eq!(stats.errors, 1);
        assert_eq!(stats.unattributed, 1);
        // Neither moved tokens into the sums.
        assert_eq!(stats.input_tokens, 0);
        assert_eq!(stats.throughput_tps, Some(0.0));
        // Both occupied the provider while they ran.
        close(stats.concurrency, 1.624 / 300.0);
    }

    #[test]
    fn a_session_is_not_a_call_and_an_in_flight_one_counts_only_as_busy() {
        let mut session = sample("openai", 6_000);
        session.status = Some(101);
        session.duration_ms = Some(5_000);
        let mut live = sample("openai", 7_000);
        live.duration_ms = None;
        let stats = sums(&[session, live]).stats("openai");
        assert_eq!(stats.requests, 1);
        assert_eq!(stats.throughput_tps, Some(0.0));
        // The live request's own age: it was in flight the whole window.
        close(stats.concurrency, 7.0 / 300.0);
    }

    #[test]
    fn a_series_points_one_minute_at_a_time() {
        // Half a minute into the minute now: the newest point is the 30
        // seconds since it began, the ones before it whole minutes.
        let mut recent = sample("openai", 5_000);
        recent.usage = Some(Usage {
            input_tokens: 10,
            output_tokens: 10,
            cached_input_tokens: 0,
            cache_write_input_tokens: 0,
            seconds: None,
        });
        let older = sample("openai", 65_000);
        let mut long = sample("openai", 200_000);
        long.duration_ms = Some(150_000);
        long.usage = None;
        let points = series(
            &[recent, older, long],
            Points {
                count: 4,
                uptime: NOW,
                full: false,
                offset: Duration::from_secs(30),
            },
        );
        assert_eq!(points.len(), 4);
        let stats: Vec<Stats> = (points.iter()).map(|p| p.stats("openai")).collect();
        // Oldest first, the ages each covers: [150,210) [90,150) [30,90)
        // [0,30). The long call began in the oldest and held the provider
        // through the next two; the newest point has run half a minute.
        assert_eq!(points[0].seconds, 60.0);
        assert_eq!(points[3].seconds, 30.0);
        assert_eq!(stats[0].requests, 1, "the call 200 s back");
        close(stats[0].concurrency, 50.0 / 60.0);
        close(stats[1].concurrency, 60.0 / 60.0);
        close(stats[2].concurrency, (40_000.0 + 812.0) / 60_000.0);
        close(stats[3].concurrency, 0.812 / 30.0);
        // A request belongs to the minute it began in, not to each it ran
        // through.
        assert_eq!(stats[1].requests, 0);
        assert_eq!(stats[1].throughput_tps, Some(0.0));
        assert_eq!(stats[2].requests, 1, "the call 65 s back");
        assert_eq!(stats[3].requests, 1, "the call 5 s back");
        close(stats[3].throughput_tps, 10.0 / 30.0);
    }

    #[test]
    fn a_series_of_a_young_gateway_has_no_numbers_before_it_started() {
        let points = series(
            &[sample("openai", 10_000)],
            Points {
                count: 3,
                uptime: Duration::from_secs(90),
                full: false,
                offset: Duration::from_secs(30),
            },
        );
        // The oldest point began before the gateway did, so it covers no
        // time at all; the newest has run the 30 seconds of its minute.
        assert_eq!(points.len(), 3);
        assert_eq!(points[0].seconds, 0.0);
        assert_eq!(points[0].stats("openai").throughput_tps, None);
        assert_eq!(points[1].seconds, 60.0);
        assert_eq!(points[2].seconds, 30.0);
    }

    #[test]
    fn a_window_whose_kept_requests_ended_at_the_oldest_still_counts_it() {
        // The log is full and its oldest request is 200 seconds back: that
        // request is the window's own edge, and it must still count.
        let old = sample("openai", 200_000);
        let metrics = summarize(
            std::slice::from_ref(&old),
            Duration::from_secs(300),
            NOW,
            true,
        );
        assert!(metrics.capped);
        let stats = metrics.stats("openai");
        assert_eq!(stats.requests, 1);
        assert_eq!(stats.ttft_samples, 1);
        assert_eq!(stats.output_tokens, 40);
    }

    #[test]
    fn a_full_log_covers_only_what_it_still_holds() {
        // The log is full and its oldest request is 89 seconds back: the
        // point that minute belongs to covers 29 of its seconds, not all 60.
        let points = series(
            &[sample("openai", 89_000)],
            Points {
                count: 3,
                uptime: Duration::from_secs(3600),
                full: true,
                offset: Duration::ZERO,
            },
        );
        assert_eq!(points[0].stats("openai").requests, 1);
        assert!(
            (points[0].seconds - 29.0).abs() < 0.1,
            "{}",
            points[0].seconds
        );
        assert_eq!(points[1].seconds, 60.0);
        // The minute now has only just begun.
        assert_eq!(points[2].seconds, 0.0);
    }

    #[test]
    fn a_loops_time_starts_at_the_requests_start_not_its_end() {
        // A 150 s request whose two steps took 100 s of model time: that
        // time is the request's first 100 s, not its last.
        let mut looped = sample("openai", 200_000);
        looped.calls = 2;
        looped.steps = 2;
        looped.steps_ms = 100_000;
        looped.duration_ms = Some(150_000);
        looped.usage = None;
        let points = series(
            &[looped],
            Points {
                count: 5,
                uptime: NOW,
                full: false,
                offset: Duration::ZERO,
            },
        );
        // Buckets, oldest first: [180,240) [120,180) [60,120) [0,60) and
        // the minute that has only just begun. The request ran 50..200 s
        // ago; its model time 50..150 s ago, so none of it is in the oldest.
        close(points[0].stats("openai").concurrency, 0.0);
        close(points[1].stats("openai").concurrency, 30.0 / 60.0);
        close(points[2].stats("openai").concurrency, 60.0 / 60.0);
        close(points[3].stats("openai").concurrency, 10.0 / 60.0);
        assert_eq!(points[0].stats("openai").requests, 1);
        assert_eq!(points[4].seconds, 0.0);
    }

    #[test]
    fn a_window_covers_what_the_kept_requests_reach() {
        // The buffer holds every request since the gateway started: the
        // numbers reach back a full window, however old the oldest is.
        let old = sample("openai", 60_000);
        let metrics = sums(std::slice::from_ref(&old));
        assert_eq!(metrics.seconds, 300.0);
        assert!(!metrics.capped);

        // A gateway younger than the window covers only its own life.
        let metrics = summarize(
            std::slice::from_ref(&old),
            Duration::from_secs(300),
            Duration::from_secs(20),
            false,
        );
        assert_eq!(metrics.seconds, 20.0);
        assert!(!metrics.capped);

        // A full buffer whose oldest request is 200 seconds back covers
        // those 200 seconds, not the five minutes.
        let old = sample("openai", 200_000);
        let metrics = summarize(
            std::slice::from_ref(&old),
            Duration::from_secs(300),
            NOW,
            true,
        );
        assert!((metrics.seconds - 200.0).abs() < 0.01);
        assert!(metrics.capped, "the kept requests ended the coverage");

        // A request older than the window falls out of every number.
        let mut outside = sample("openai", 400_000);
        outside.usage = None;
        let metrics = sums(&[sample("openai", 10_000), outside]);
        assert_eq!(metrics.seconds, 300.0);
        assert_eq!(metrics.stats("openai").requests, 1);
    }

    #[test]
    fn no_samples_mean_no_rates_and_no_provider() {
        let metrics = sums(&[]);
        // The gateway is older than the window, and served nothing in it.
        assert_eq!(metrics.seconds, 300.0);
        let stats = metrics.stats("openai");
        assert_eq!(stats.requests, 0);
        assert_eq!(stats.ttft_ms, None);
        assert_eq!(stats.tpot_ms, None);
        assert_eq!(stats.throughput_tps, None);
        assert_eq!(stats.concurrency, None);
        assert_eq!(stats.cache_hit_rate, None);
        assert_eq!(stats.context_tokens, None);
    }

    #[test]
    fn a_cache_count_cannot_exceed_the_input_it_belongs_to() {
        let mut cached = sample("openai", 1_000);
        cached.usage = Some(Usage {
            input_tokens: 10,
            output_tokens: 2,
            cached_input_tokens: 90,
            cache_write_input_tokens: 0,
            seconds: None,
        });
        assert_eq!(sums(&[cached]).stats("openai").cache_hit_rate, Some(1.0));
    }
}
