import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import type { Overview, Provider, ProviderPoint, ProvidersSeries, RequestRecord } from "@/lib/api";
import { json, renderApp, serve } from "@/test/render";
import { RespanStatus } from "@/components/respan-status";
import { OverviewPage } from "./overview";

const overview: Overview = {
  version: "1.2.3",
  listen: "127.0.0.1:8080",
  started_at: "2026-10-10T12:00:00.000Z",
  uptime_seconds: 3700,
  reloaded_at: null,
  auth_required: true,
  config_source: "file",
  config_path: "gateway.toml",
  history: 1000,
  totals: { requests: 200, errors: 10, in_flight: 2, input_tokens: 1500, output_tokens: 4200 },
};

const provider: Provider = {
  name: "anthropic",
  vendor: "anthropic",
  formats: ["anthropic-messages"],
  kinds: ["chat"],
  base_url: "https://api.anthropic.com",
  credentials: "gateway",
  requests: 40,
  errors: 2,
  avg_latency_ms: 1250,
  input_tokens: 0,
  output_tokens: 0,
  window: {
    requests: 0, errors: 0, input_tokens: 0, output_tokens: 0,
    ttft_ms: null, tpot_ms: null, throughput_tps: null, concurrency: null,
    cache_hit_rate: null, context_tokens: null,
    ttft_samples: 0, tpot_samples: 0, unattributed: 0,
  },
};

const metricsWindow = { seconds: 300, capped: false };

const record: RequestRecord = {
  id: "r_000001",
  started_at: "2026-10-10T12:00:00.000Z",
  method: "POST",
  path: "/v1/chat/completions",
  format: "openai-chat",
  kind: "chat",
  model: "claude-sonnet-4-5",
  provider: "anthropic",
  status: 200,
  duration_ms: 812,
  ttfb_ms: 230,
  stream: false,
  usage: { input_tokens: 12, output_tokens: 40 },
  error: null,
};

const point = (over: Partial<ProviderPoint> = {}): ProviderPoint => ({
  seconds: 60,
  requests: 2,
  errors: 0,
  input_tokens: 900,
  output_tokens: 120,
  ttft_ms: 230,
  tpot_ms: 18.6,
  throughput_tps: 2,
  concurrency: 0.4,
  cache_hit_rate: 0.72,
  context_tokens: 3200,
  ttft_samples: 2,
  tpot_samples: 2,
  unattributed: 0,
  ...over,
});

// Two providers, three minutes: the oldest minute before the gateway
// started, and the middle one without a call of its own.
// Three minutes ending now, so each point is labelled by its own.
const series: ProvidersSeries = {
  minutes: 3,
  bucket_seconds: 60,
  from: new Date(Math.floor(Date.now() / 60_000) * 60_000 - 120_000).toISOString(),
  providers: [
    {
      name: "anthropic",
      points: [point({ seconds: 0, requests: 0, throughput_tps: null, concurrency: null, ttft_ms: null }), point({ requests: 0, output_tokens: 0, throughput_tps: 0, ttft_ms: null }), point()],
    },
    {
      name: "openai",
      points: [point({ seconds: 0, requests: 0, throughput_tps: null }), point({ ttft_ms: 640, tpot_ms: 22.5 }), point({ ttft_ms: 610, tpot_ms: 31.2 })],
    },
  ],
};

const api = (over: { providers?: Provider[]; requests?: RequestRecord[] } = {}) =>
  serve({
    "GET /ui/api/overview": () => json(overview),
    "GET /ui/api/providers": () => json({ window: metricsWindow, providers: over.providers ?? [provider] }),
    "GET /ui/api/providers/series": () => json(series),
    "GET /ui/api/requests": () => json({ requests: over.requests ?? [record] }),
  });

describe("OverviewPage", () => {
  it("shows the totals, the providers and the recent requests", async () => {
    api();
    renderApp(<OverviewPage />);
    expect(await screen.findByText(/v1\.2\.3/)).toBeInTheDocument();
    expect(screen.getByText(/keys required/)).toBeInTheDocument();
    expect(await screen.findByText("5.0%")).toBeInTheDocument();
    expect(screen.getByText("10 errors")).toBeInTheDocument();
    expect(screen.getByText("config: gateway.toml")).toBeInTheDocument();
    expect(await screen.findByText("1 configured")).toBeInTheDocument();
    expect(screen.getAllByText("anthropic").length).toBeGreaterThan(0);
    expect(await screen.findByText("claude-sonnet-4-5")).toBeInTheDocument();
  });

  it("draws one line for the busiest provider, and more when picked", async () => {
    api();
    renderApp(<OverviewPage />);
    expect(await screen.findByText("Per minute, last 30 minutes")).toBeInTheDocument();
    for (const label of [
      "Time to first token",
      "Time per output token",
      "Tokens per second",
      "Concurrency",
      "Cache hit",
      "Context",
    ]) {
      expect(await screen.findByRole("heading", { name: label })).toBeInTheDocument();
    }
    // One line by default: openai served more of the window than anthropic.
    expect(screen.getAllByRole("img", { name: /^Time to first token of openai/ })).toHaveLength(1);
    expect(screen.queryByRole("img", { name: /^Time to first token of anthropic/ })).toBeNull();
    expect(screen.getAllByText("610 ms").length).toBeGreaterThan(0);
    expect(screen.queryByText("230 ms")).toBeNull();

    // Picking anthropic draws it too, at its own newest minute.
    const pick = screen.getByRole("button", { name: "anthropic" });
    expect(pick).toHaveAttribute("aria-pressed", "false");
    await userEvent.click(pick);
    expect(pick).toHaveAttribute("aria-pressed", "true");
    expect(screen.getAllByRole("img", { name: /^Time to first token of anthropic/ })).toHaveLength(1);
    expect(screen.getAllByText("230 ms").length).toBeGreaterThan(0);

    // Turning openai off leaves anthropic, the one that is on.
    const opened = screen.getByRole("button", { name: "openai" });
    await userEvent.click(opened);
    expect(opened).toHaveAttribute("aria-pressed", "false");
    expect(screen.queryByRole("img", { name: /of openai/ })).toBeNull();

    // The last one on can be turned off too: then nothing is drawn.
    await userEvent.click(pick);
    expect(pick).toHaveAttribute("aria-pressed", "false");
    expect(screen.queryByRole("img", { name: /of anthropic/ })).toBeNull();
    expect(screen.getByText(/No provider picked/)).toBeInTheDocument();

    // Picking one again draws it alone.
    await userEvent.click(pick);
    expect(pick).toHaveAttribute("aria-pressed", "true");
    expect(screen.getAllByRole("img", { name: /^Time to first token of anthropic/ })).toHaveLength(1);
    expect(screen.queryByText(/No provider picked/)).toBeNull();
  });

  it("teaches the first request and how to add a provider when there is nothing yet", async () => {
    api({ providers: [], requests: [] });
    renderApp(<OverviewPage />);
    expect(await screen.findByText("No requests yet")).toBeInTheDocument();
    expect(await screen.findByText(/No providers yet/)).toBeInTheDocument();
    expect(screen.getByText(/curl .*\/v1\/chat\/completions/)).toBeInTheDocument();
  });

  it("says the overview could not be loaded", async () => {
    serve({});
    renderApp(<OverviewPage />);
    expect(await screen.findByText("Couldn't load the overview")).toBeInTheDocument();
    expect(screen.getByRole("alert")).toBeInTheDocument();
  });
});

describe("RespanStatus", () => {
  const ok = { sent: 1234, rejected: 0, failed: 0, dropped: 0, ok_at: new Date().toISOString(), error: null, failing: false };

  it("says how many spans were sent", () => {
    render(<RespanStatus health={ok} />);
    expect(screen.getByText(/1,234 spans sent · last just now/)).toBeInTheDocument();
  });

  it("says why traces are not reaching Respan", () => {
    const failing = { ...ok, failed: 40, failing: true, error: { at: ok.ok_at, message: "Respan answered 401 Unauthorized: Invalid API key" } };
    render(<RespanStatus health={failing} />);
    expect(screen.getByRole("alert")).toHaveTextContent("Traces aren't reaching Respan");
    expect(screen.getByText(/Invalid API key/)).toBeInTheDocument();
    expect(screen.getByText(/40 spans lost/)).toBeInTheDocument();
  });

  it("counts what Respan did not take", () => {
    render(<RespanStatus health={{ ...ok, rejected: 3, dropped: 2 }} />);
    expect(screen.getByText("3 spans not taken · 2 traces dropped")).toBeInTheDocument();
  });
});
