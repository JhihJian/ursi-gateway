import { KeyRound, List, Server } from "lucide-react";
import { useState } from "react";
import type { ReactNode } from "react";
import { Link } from "react-router";
import { CodeBlock } from "@/components/code-block";
import { CopyButton } from "@/components/copy-button";
import { EmptyState } from "@/components/empty-state";
import { PageHeader } from "@/components/page-header";
import { ProviderIcon } from "@/components/provider-icon";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { Skeleton } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import { useConfig, useProviders, useSwitchProvider } from "@/hooks/queries";
import type { MetricsWindow, Provider, ProviderWindowStats } from "@/lib/api";
import { formatCount, formatMs, formatPercent, formatTps } from "@/lib/format";
import { describeError } from "@/lib/query-client";
import { ProviderModelsSheet } from "./provider-models-sheet";

const exampleConfig = `[providers.openai]
vendor = "openai"
key = "env:OPENAI_API_KEY"`;

function Metric({ label, value, title }: { label: string; value: string; title?: string }) {
  return (
    <div className="grid gap-0.5" title={title}>
      <span className="text-[11px] text-muted-foreground">{label}</span>
      <span className="font-mono text-sm font-medium tabular">{value}</span>
    </div>
  );
}

function Chips({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="grid gap-1.5">
      <span className="text-[11px] font-medium tracking-wide text-muted-foreground uppercase">{label}</span>
      <div className="flex flex-wrap gap-1.5">{children}</div>
    </div>
  );
}

/** What the window's footnote explains: what it covers, and how it sampled. */
function footnoteTitle(w: MetricsWindow, seen: ProviderWindowStats): string {
  const samples =
    `${formatCount(seen.ttft_samples)} timed first tokens, ` +
    `${formatCount(seen.tpot_samples)} timed token streams`;
  const window = w.capped
    ? "The gateway keeps request_log.history requests in memory, and this window is as far back as they reach."
    : "The gateway measures the last five minutes, or its own age when it is younger.";
  return `${window} ${samples}.`;
}

/** How far back the recent numbers reach: "Last 5 minutes", "Last 42 seconds". */
function windowLabel(w: MetricsWindow): string {
  const seconds = Math.max(1, Math.round(w.seconds));
  if (seconds >= 60) {
    const minutes = Math.round(seconds / 60);
    return `Last ${minutes} minute${minutes === 1 ? "" : "s"}`;
  }
  return `Last ${seconds} second${seconds === 1 ? "" : "s"}`;
}

function formatConcurrency(n: number | null): string {
  return n == null ? "—" : `${n.toFixed(2)}×`;
}

function ProviderCard({ provider: p, window: w }: { provider: Provider; window: MetricsWindow }) {
  const seen = p.window;
  const gatewayKey = p.credentials === "gateway";
  const [modelsOpen, setModelsOpen] = useState(false);
  const { data: config } = useConfig();
  const writable = config?.source === "file";
  const toggle = useSwitchProvider(p.name);
  return (
    <Card className={`min-w-0 gap-5 ${p.enabled ? "" : "opacity-70"}`}>
      <CardHeader className="gap-1">
        <div className="flex items-start justify-between gap-3">
          <div className="flex min-w-0 items-center gap-2.5">
            <ProviderIcon name={p.name} vendor={p.vendor} baseUrl={p.base_url} />
            <div className="min-w-0">
              <div className="flex items-center gap-2">
                <CardTitle className="truncate text-base">{p.name}</CardTitle>
                {!p.enabled && (
                  <Badge variant="outline" className="shrink-0 font-normal text-muted-foreground">
                    off
                  </Badge>
                )}
              </div>
              {p.vendor && p.vendor !== p.name && (
                <div className="truncate text-xs text-muted-foreground">{p.vendor}</div>
              )}
            </div>
          </div>
          <div className="flex shrink-0 items-center gap-1.5">
            {!gatewayKey && (
              <Badge
                variant="outline"
                className="font-normal text-muted-foreground"
                title="No key in the config: it gets none from the gateway, only each caller's own credentials (Authorization, x-api-key or x-goog-api-key) if they bring any beyond their gateway key"
              >
                <KeyRound /> No key
              </Badge>
            )}
            <Switch
              checked={p.enabled}
              disabled={!writable || toggle.isPending}
              onCheckedChange={(on) => toggle.mutate(on)}
              aria-label={`Switch ${p.name} ${p.enabled ? "off" : "on"}`}
              title={
                !writable
                  ? "The config has no file to write the switch into"
                  : p.enabled
                    ? "Writes enabled = false into the config and reloads: no request goes to it, its models are not listed, routes fall to their next candidate"
                    : "Reloads with it on"
              }
            />
          </div>
        </div>
        <div className="flex min-w-0 items-center gap-1 pt-1">
          <p className="truncate font-mono text-xs text-muted-foreground" title={p.base_url}>
            {p.base_url}
          </p>
          {p.base_url && (
            <CopyButton value={p.base_url} label="Copy base URL" className="size-6 shrink-0" />
          )}
        </div>
      </CardHeader>
      <CardContent className="flex flex-1 flex-col gap-4">
        <div className="flex min-w-0 items-center justify-between gap-2">
          <Chips label="Serves">
            {p.kinds.map((k) => (
              <Badge key={k} className="bg-brand-soft font-normal text-brand">
                {k}
              </Badge>
            ))}
          </Chips>
          <Button
            variant="outline"
            size="sm"
            className="h-7 shrink-0"
            onClick={() => setModelsOpen(true)}
          >
            <List />
            Models
          </Button>
        </div>
        {modelsOpen && (
          <ProviderModelsSheet
            name={p.name}
            configWritable={writable}
            onClose={() => setModelsOpen(false)}
          />
        )}
        <Chips label="Formats">
          {p.formats.map((f) => (
            <Badge key={f} variant="secondary" className="font-mono text-[11px] font-normal">
              {f}
            </Badge>
          ))}
        </Chips>
        <div className="mt-auto grid gap-3">
          <h3 className="text-xs font-medium" title="Every request since the gateway started.">
            All time
          </h3>
          <div className="grid grid-cols-3 gap-3">
            <Metric label="Requests" value={formatCount(p.requests)} title="Since the gateway started." />
            <Metric
              label="Errors"
              value={p.requests ? formatPercent(p.errors / p.requests) : "—"}
              title="Since the gateway started."
            />
            <Metric label="Avg latency" value={formatMs(p.avg_latency_ms)} title="Since the gateway started." />
          </div>
        </div>
        <div className="grid gap-3 border-t pt-3">
          <div className="grid grid-cols-3 gap-3">
            <Metric
              label="TTFT"
              value={formatMs(seen.ttft_ms)}
              title={`Mean time to the first streamed byte, from ${seen.ttft_samples} streaming sample${seen.ttft_samples === 1 ? "" : "s"}. The gateway's view: request parsing, routing, provider queueing and prefill included, and the first frame may be a message start rather than content.`}
            />
            <Metric
              label="TPOT"
              value={formatMs(seen.tpot_ms)}
              title={`Mean milliseconds per output token after the first, over ${seen.tpot_samples} sample${seen.tpot_samples === 1 ? "" : "s"}: (duration − first token) ÷ (output tokens − 1). The gateway's view, network and client backpressure included.`}
            />
            <Metric
              label="Tokens/s"
              value={formatTps(seen.throughput_tps)}
              title="Output tokens the provider delivered per second over the window, across all concurrent calls."
            />
          </div>
          <div className="grid grid-cols-3 gap-3">
            <Metric
              label="Concurrency"
              value={formatConcurrency(seen.concurrency)}
              title="Mean calls in flight: call durations summed over the window. Tokens/s ≈ concurrency × 1000 ÷ TPOT when prefill is small."
            />
            <Metric
              label="Cache hit"
              value={seen.cache_hit_rate == null ? "—" : formatPercent(seen.cache_hit_rate)}
              title="Of the input tokens successful calls reported, the share read from the provider's cache. A provider that does not report cache counts reads as zero."
            />
            <Metric
              label="Context"
              value={seen.context_tokens == null ? "—" : formatCount(Math.round(seen.context_tokens))}
              title="Mean input tokens per model call, tool loop steps counted as calls."
            />
          </div>
          <p className="text-[11px] text-muted-foreground" title={footnoteTitle(w, seen)}>
            {windowLabel(w)} · {formatCount(seen.requests)} request{seen.requests === 1 ? "" : "s"}
            {seen.unattributed > 0 &&
              `, ${formatCount(seen.unattributed)} of them calling more than one provider and left out`}
          </p>
        </div>
      </CardContent>
    </Card>
  );
}

export function ProvidersPage() {
  const { data, isPending, error } = useProviders();
  return (
    <div className="grid gap-6">
      <PageHeader
        title="Providers"
        description={<>Upstreams the gateway can call, what they speak and how they're doing. Tool servers are under <Link to="/tools" className="underline">Tools</Link>.</>}
      />
      {isPending ? (
        <div className="grid gap-4 md:grid-cols-2 xl:grid-cols-3">
          {Array.from({ length: 3 }, (_, i) => (
            <Skeleton key={i} className="h-80 rounded-xl" />
          ))}
        </div>
      ) : error && !data ? (
        <div
          role="alert"
          className="rounded-lg border border-destructive/30 bg-destructive/5 p-3 text-sm"
        >
          <p className="font-medium">Couldn't load providers</p>
          <p className="text-muted-foreground">{describeError(error)}</p>
        </div>
      ) : data?.providers.length ? (
        <div className="grid gap-4 md:grid-cols-2 xl:grid-cols-3">
          {data.providers.map((p) => (
            <ProviderCard key={p.name} provider={p} window={data.window} />
          ))}
        </div>
      ) : (
        <EmptyState icon={Server} title="No providers configured">
          <p>Add a provider to gateway.toml and restart the gateway:</p>
          <CodeBlock className="w-full text-left" code={exampleConfig} />
        </EmptyState>
      )}
    </div>
  );
}
