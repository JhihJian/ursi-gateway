import { useState } from "react";
import { Card, CardContent, CardHeader } from "@/components/ui/card";
import { Skeleton } from "@/components/ui/skeleton";
import { useProviderSeries } from "@/hooks/queries";
import type { ProviderPoint, ProviderSeries } from "@/lib/api";
import { formatCount, formatMs, formatPercent, formatTps } from "@/lib/format";
import { cn } from "@/lib/utils";

/** How many minutes of history the charts ask for. */
const MINUTES = 30;

/** One line per provider, in the order the providers are configured. */
const palette = [
  "#2563eb",
  "#d97706",
  "#059669",
  "#7c3aed",
  "#dc2626",
  "#0891b2",
  "#65a30d",
  "#db2777",
];

type Field =
  | "ttft_ms"
  | "tpot_ms"
  | "throughput_tps"
  | "concurrency"
  | "cache_hit_rate"
  | "context_tokens";

interface Measure {
  key: Field;
  label: string;
  unit: string;
  show: (value: number) => string;
  /** The most a full line can be, where it is not just the data's peak. */
  ceiling?: number;
  hint: string;
}

const measures: Measure[] = [
  {
    key: "ttft_ms",
    label: "Time to first token",
    unit: "per call",
    show: formatMs,
    hint: "Mean wait for the first streamed byte the gateway passed on: its parsing and routing, the provider's queue and prefill, and the first frame, which may be a message start. A minute counts the calls that began in it.",
  },
  {
    key: "tpot_ms",
    label: "Time per output token",
    unit: "after the first",
    show: formatMs,
    hint: "(duration − first token) ÷ (output tokens − 1): how long each token after the first took to arrive, the gateway's network and the client's reading included.",
  },
  {
    key: "throughput_tps",
    label: "Tokens per second",
    unit: "across all calls",
    show: formatTps,
    hint: "Output tokens the provider delivered per second of the minute, over every call. A call's tokens count in the minute it began, so a long stream shows them once rather than spread out.",
  },
  {
    key: "concurrency",
    label: "Concurrency",
    unit: "calls in flight",
    show: (n) => `${n.toFixed(2)}×`,
    hint: "Mean calls the provider had in flight during the minute, each counted for the part of it it ran, so a stream that crosses minutes holds a slot in each.",
  },
  {
    key: "cache_hit_rate",
    label: "Cache hit",
    unit: "of input tokens",
    show: formatPercent,
    ceiling: 1,
    hint: "Of the input tokens the minute's calls reported, the share their provider read from its cache. A provider that reports no cache counts reads as zero here.",
  },
  {
    key: "context_tokens",
    label: "Context",
    unit: "tokens per call",
    show: (n) => formatCount(Math.round(n)),
    hint: "Mean input tokens of a model call in the minute, a tool loop's steps counted one call each.",
  },
];

/** One point's value for `key`, or `null` where the minute has none. */
function valueAt(point: ProviderPoint | undefined, key: Field): number | null {
  // A minute the gateway did not cover at all is unknown, not zero.
  if (!point || point.seconds <= 0) return null;
  const value = point[key];
  return typeof value === "number" ? value : null;
}

/** A provider's values for one measure, oldest first. */
function lineOf(series: ProviderSeries, key: Field): (number | null)[] {
  return series.points.map((point) => valueAt(point, key));
}

/** A provider on a chart, with the color and line it is drawn in. */
interface Line {
  series: ProviderSeries;
  color: string;
  /** A provider past the palette's colors is drawn dashed, not recolored. */
  dashed: boolean;
}

/** `series` in the palette's order, each with its own color. */
function colored(series: ProviderSeries[]): Line[] {
  return series.map((s, i) => ({
    series: s,
    color: palette[i % palette.length],
    dashed: i >= palette.length,
  }));
}

/**
 * The providers a chart draws before anyone picks: the one the window's
 * calls went to most, so one line is a line worth reading.
 */
function busiest(series: ProviderSeries[]): string[] {
  const calls = (s: ProviderSeries) =>
    s.points.reduce((n, point) => n + (point.seconds > 0 ? point.requests : 0), 0);
  const first = series.reduce<ProviderSeries | null>(
    (best, s) => (best === null || calls(s) > calls(best) ? s : best),
    null,
  );
  return first ? [first.name] : [];
}

/** Where a value sits in the 100×40 plot every chart shares. */
const plot = {
  x: (index: number, count: number) => (count > 1 ? (index * 100) / (count - 1) : 50),
  y: (value: number, max: number) => 38 - 34 * Math.min(1, value / max),
};

/** The line of `values`, broken where a minute has none, and the lone points. */
function segments(values: (number | null)[], max: number) {
  const lines: string[] = [];
  const dots: { x: number; y: number }[] = [];
  let open = "";
  let lone: { x: number; y: number } | null = null;
  values.forEach((value, i) => {
    if (value === null) {
      if (open) lines.push(open);
      open = "";
      if (lone) dots.push(lone);
      lone = null;
      return;
    }
    const at = { x: plot.x(i, values.length), y: plot.y(value, max) };
    open += `${open ? " L" : "M"}${at.x.toFixed(2)},${at.y.toFixed(2)}`;
    lone = at;
  });
  if (open) lines.push(open);
  if (lone) dots.push(lone);
  return { lines, dots };
}

function Chart({
  values,
  max,
  color,
  dashed,
  active,
  label,
}: {
  values: (number | null)[];
  max: number;
  color: string;
  /** A provider past the palette's colors is drawn dashed, not recolored. */
  dashed: boolean;
  active: number | null;
  label: string;
}) {
  const { lines, dots } = segments(values, max);
  const pointed = active === null ? null : values[active];
  return (
    <svg
      viewBox="0 0 100 40"
      preserveAspectRatio="none"
      className="absolute inset-0 h-full w-full overflow-visible"
      role="img"
      aria-label={label}
    >
      {[10, 20, 30].map((at) => (
        <line
          key={at}
          x1="0"
          x2="100"
          y1={at}
          y2={at}
          className="stroke-border"
          strokeDasharray="2 4"
          vectorEffect="non-scaling-stroke"
        />
      ))}
      {lines.map((d, i) => (
        <path
          key={i}
          d={d}
          fill="none"
          stroke={color}
          strokeWidth="1.5"
          strokeDasharray={dashed ? "3 2" : undefined}
          strokeLinejoin="round"
          strokeLinecap="round"
          vectorEffect="non-scaling-stroke"
        />
      ))}
      {/* A minute on its own has no line to draw, so it is a dot. */}
      {dots.map((dot, i) => (
        <circle key={i} cx={dot.x} cy={dot.y} r="0.9" fill={color} />
      ))}
      {active !== null && pointed != null && (
        <circle cx={plot.x(active, values.length)} cy={plot.y(pointed, max)} r="0.9" fill={color} />
      )}
    </svg>
  );
}

/** The value at `index`, per drawn provider, as compact colored text. */
function Readout({
  lines,
  of,
  show,
  index,
}: {
  lines: Line[];
  of: Field;
  show: (value: number) => string;
  index: number;
}) {
  const shown = lines
    .map((line) => ({ line, value: valueAt(line.series.points[index], of) }))
    .filter((p): p is { line: Line; value: number } => p.value !== null);
  if (!shown.length) return <span className="text-muted-foreground">—</span>;
  return (
    <span className="flex flex-wrap items-center justify-end gap-x-2 gap-y-0.5">
      {shown.map(({ line, value }) => (
        <span key={line.series.name} className="flex items-center gap-1">
          <span aria-hidden className="size-1.5 rounded-full" style={{ background: line.color }} />
          <span className="text-muted-foreground">{line.series.name}</span>
          <span className="tabular">{show(value)}</span>
        </span>
      ))}
    </span>
  );
}

/**
 * What each provider did, minute by minute: its first token, its tokens
 * after it, what it delivered, and the load it did that under.
 */
export function ProviderMetrics({ className }: { className?: string }) {
  const [active, setActive] = useState<number | null>(null);
  // Which providers to draw: none picked yet means the busiest alone.
  const [picked, setPicked] = useState<string[] | null>(null);
  const { data, isPending, isError, error } = useProviderSeries(MINUTES);
  const series = data?.providers ?? [];
  const all = colored(series);
  // The default is the busiest provider at the first sight of data, pinned
  // then: traffic moving elsewhere later does not swap the line underfoot.
  if (picked === null && series.length > 0) setPicked(busiest(series));
  const names = picked ?? busiest(series);
  const drawn = all.filter((line) => names.includes(line.series.name));
  const lines = drawn.length > 0 ? drawn : all.slice(0, 1);
  const minutes = data?.minutes ?? MINUTES;
  const bucketMs = (data?.bucket_seconds ?? 60) * 1000;
  // The oldest point's minute, so each point is labelled by its own.
  const from = data ? Date.parse(data.from) : Number.NaN;
  const points = series[0]?.points.length ?? 0;
  const index = Math.max(0, Math.min(points - 1, active ?? points - 1));
  const minute = Number.isNaN(from) ? null : new Date(from + index * bucketMs);
  const clock = minute
    ? minute.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" })
    : "";
  const ago = Math.round(((points - 1 - index) * bucketMs) / 60_000);

  const empty = !isPending && !isError && series.length === 0;

  return (
    <Card className={cn("px-5", className)}>
      <CardHeader className="flex flex-row flex-wrap items-center justify-between gap-3 px-0">
        <div>
          <div className="text-xs font-medium text-muted-foreground">
            Per minute, last {minutes} minutes
          </div>
          <div className="mt-1 flex items-baseline gap-2 text-lg font-semibold tracking-tight tabular">
            {isPending ? <Skeleton className="h-6 w-16" /> : clock}
            <span className="text-xs font-normal tracking-normal text-muted-foreground">
              {ago <= 0 ? "this minute" : `${ago} min ago`}
            </span>
          </div>
        </div>
        <div className="flex flex-wrap items-center gap-1" role="group" aria-label="Providers shown">
          {all.map((line) => {
            const on = lines.some((l) => l.series.name === line.series.name);
            return (
              <button
                key={line.series.name}
                type="button"
                aria-pressed={on}
                // One line stays: the last one on cannot be turned off.
                disabled={on && lines.length === 1}
                title={
                  on && lines.length === 1
                    ? `${line.series.name} stays on: pick another before turning it off`
                    : on
                      ? `Stop drawing ${line.series.name}`
                      : `Draw ${line.series.name} too`
                }
                onClick={() =>
                  setPicked(
                    on
                      ? lines.map((l) => l.series.name).filter((n) => n !== line.series.name)
                      : [...lines.map((l) => l.series.name), line.series.name],
                  )
                }
                className={cn(
                  "flex items-center gap-1.5 rounded-full border px-2 py-0.5 text-[11px] transition-colors",
                  on
                    ? "border-border bg-muted/60 text-foreground"
                    : "border-transparent text-muted-foreground hover:bg-muted/40",
                  on && lines.length === 1 && "cursor-default",
                )}
              >
                <span
                  aria-hidden
                  className="size-2 rounded-full"
                  style={{ background: on ? line.color : "currentColor" }}
                />
                {line.series.name}
              </button>
            );
          })}
        </div>
      </CardHeader>
      <CardContent className="grid gap-x-6 gap-y-5 px-0 md:grid-cols-2 xl:grid-cols-3">
        {isPending && Array.from({ length: 6 }, (_, i) => <Skeleton key={i} className="h-28" />)}
        {isError && !data && (
          <p className="text-sm text-muted-foreground">
            Couldn't load provider metrics. {error instanceof Error ? error.message : null}
          </p>
        )}
        {empty && (
          <p className="text-sm text-muted-foreground">
            No provider served anything yet, so there is nothing to plot.
          </p>
        )}
        {!isPending &&
          !isError &&
          !empty &&
          measures.map((measure) => {
            const values = lines.map((line) => ({
              ...line,
              values: lineOf(line.series, measure.key),
            }));
            const peak = Math.max(
              0,
              ...values.flatMap((line) => line.values.map((v) => v ?? 0)),
            );
            const max = measure.ceiling ?? Math.max(peak, 0.0001);
            return (
              <section key={measure.key} className="grid gap-1.5" title={measure.hint}>
                <div className="flex items-baseline justify-between gap-2">
                  <h3 className="text-xs font-medium">{measure.label}</h3>
                  <span className="truncate text-[11px] text-muted-foreground tabular">
                    {peak > 0 ? `${measure.unit} · peak ${measure.show(peak)}` : measure.unit}
                  </span>
                </div>
                <div
                  className="relative h-20 touch-pan-y"
                  onPointerMove={(e) => {
                    const box = e.currentTarget.getBoundingClientRect();
                    const ratio = (e.clientX - box.left) / box.width;
                    setActive(
                      Math.min(points - 1, Math.max(0, Math.round(ratio * (points - 1)))),
                    );
                  }}
                  onPointerLeave={() => setActive(null)}
                >
                  {active !== null && points > 1 && (
                    <span
                      className="pointer-events-none absolute inset-y-0 z-10 w-px bg-foreground/15"
                      style={{ left: `${(index / (points - 1)) * 100}%` }}
                    />
                  )}
                  {values.map((line) => (
                    <Chart
                      key={line.series.name}
                      values={line.values}
                      max={max}
                      color={line.color}
                      dashed={line.dashed}
                      active={active}
                      label={`${measure.label} of ${line.series.name} per minute`}
                    />
                  ))}
                </div>
                <div className="text-[11px] tabular">
                  <Readout lines={lines} of={measure.key} show={measure.show} index={index} />
                </div>
              </section>
            );
          })}
      </CardContent>
      {!isPending && !isError && !empty && (
        <div className="flex justify-between text-[11px] text-muted-foreground tabular">
          <span>{minutes} min ago</span>
          <span>now</span>
        </div>
      )}
    </Card>
  );
}
