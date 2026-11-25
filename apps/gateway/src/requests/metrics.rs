//! What a provider's kept requests say about a window: the latency and rate
//! of its calls, and the conditions they ran under.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde::Serialize;

use super::log::Entry;
use super::record::Usage;

/// How far back the provider metrics look, unless the kept requests end
/// their coverage sooner.
pub const WINDOW: Duration = Duration::from_secs(300);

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
    let mut oldest = Duration::ZERO;
    let mut accs: HashMap<&str, Acc> = HashMap::new();
    for sample in samples {
        let age = now.saturating_duration_since(sample.started);
        oldest = oldest.max(age);
        if age > window {
            continue;
        }
        accs.entry(&sample.provider).or_default().add(sample, age);
    }
    // The numbers reach back a window, or the gateway's whole life. Once
    // the kept requests fill the log, they reach back only to their oldest.
    let reach = window.min(uptime);
    let capped = full && oldest < reach;
    let covered = if capped { oldest } else { reach };
    // A tenth of a second is enough to say how far back the numbers reach.
    let seconds = (covered.as_secs_f64() * 10.0).round() / 10.0;
    Metrics {
        seconds,
        capped,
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

impl Acc {
    fn add(&mut self, sample: &Sample, age: Duration) {
        let millis = |d: Duration| d.as_millis().try_into().unwrap_or(u64::MAX);
        let Some(duration) = sample.duration_ms else {
            // In flight: it occupies a slot, and counts as one.
            self.busy_ms = self.busy_ms.saturating_add(millis(age));
            return;
        };
        self.requests += 1;
        if sample.failed {
            self.errors += 1;
        }
        // A session's `101` opens a stream; its duration is the session's,
        // not a call's, and its usage the sum of the session's requests.
        if sample.status == Some(101) {
            return;
        }
        // A tool loop's step durations are the model's time alone, without
        // the tools it waited for.
        self.busy_ms = self.busy_ms.saturating_add(match sample.steps {
            0 => duration,
            _ => sample.steps_ms,
        });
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
            seconds: None,
        });
        let mut second = sample("openai", 5_000);
        second.ttfb_ms = Some(120);
        second.duration_ms = Some(620);
        second.usage = Some(Usage {
            input_tokens: 8,
            output_tokens: 20,
            cached_input_tokens: 4,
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
            seconds: None,
        });
        assert_eq!(sums(&[cached]).stats("openai").cache_hit_rate, Some(1.0));
    }
}
