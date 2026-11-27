import { useState } from "react";
import { Activity, ArrowDownToLine, ArrowUpFromLine, CircleDollarSign } from "lucide-react";
import { PageHeader } from "@/components/page-header";
import { StatCard } from "@/components/stat-card";
import { Card, CardContent, CardHeader } from "@/components/ui/card";
import { Skeleton } from "@/components/ui/skeleton";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import { useStatistics } from "@/hooks/queries";
import type { ModelUsageSeries, UsagePoint } from "@/lib/api";
import { formatCount, formatEstimated, formatPercent } from "@/lib/format";
import { cn } from "@/lib/utils";

/** The windows the page offers, and the one it opens at. */
const ranges = [
  { minutes: 30, label: "30m" },
  { minutes: 60, label: "1h" },
  { minutes: 360, label: "6h" },
  { minutes: 1440, label: "24h" },
  { minutes: 7 * 1440, label: "7d" },
  { minutes: 30 * 1440, label: "30d" },
] as const;

/** How many minutes the page asks for when it opens. */
const DEFAULT_MINUTES = 360;

/**
 * Beyond this many points a chart thins its line to, sampling the
 * series so 30 days of hours still draw, gaps and all.
 */
const PLOT_POINTS_MAX = 400;

/** Every `step`-th point of `values`, keeping the last, gaps and all. */
function thinned<T>(values: T[], step: number): T[] {
  if (step <= 1) return values;
  const out: T[] = [];
  for (let i = 0; i < values.length; i += step) out.push(values[Math.min(i, values.length - 1)]);
  return out;
}

/** One line per provider × model, in the order the report lists them. */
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

const keyOf = (series: ModelUsageSeries) => `${series.provider}/${series.model}`;

/** Dashed rules behind a chart's lines. */
function Grid() {
  return (
    <svg viewBox="0 0 100 40" preserveAspectRatio="none" className="absolute inset-0 h-full w-full" aria-hidden>
      {[10, 20, 30].map((row) => (
        <line
          key={row}
          x1="0"
          x2="100"
          y1={row}
          y2={row}
          className="stroke-border"
          strokeDasharray="2 4"
          vectorEffect="non-scaling-stroke"
        />
      ))}
    </svg>
  );
}

/** One measure of one series, drawn as a line where its minute holds a point. */
function Segments({ values, color, dim }: { values: (number | null)[]; color: string; dim?: boolean }) {
  const count = values.length;
  const at = (i: number) => (count > 1 ? (i * 100) / (count - 1) : 50);
  const peak = Math.max(0.0001, ...values.map((v) => v ?? 0));
  const y = (v: number) => 38 - 34 * Math.min(1, v / peak);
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
    const point = { x: at(i), y: y(value) };
    open += `${open ? " L" : "M"}${point.x.toFixed(2)},${point.y.toFixed(2)}`;
    lone = point;
  });
  if (open) lines.push(open);
  if (lone) dots.push(lone);
  return (
    <svg
      viewBox="0 0 100 40"
      preserveAspectRatio="none"
      className="absolute inset-0 h-full w-full overflow-visible"
      aria-hidden
    >
      {lines.map((d, i) => (
        <path
          key={i}
          d={d}
          fill="none"
          stroke={color}
          strokeOpacity={dim ? 0.45 : 1}
          strokeWidth="1.5"
          strokeLinejoin="round"
          strokeLinecap="round"
          vectorEffect="non-scaling-stroke"
        />
      ))}
      {dots.map((dot, i) => (
        <circle key={i} cx={dot.x} cy={dot.y} r="0.9" fill={color} fillOpacity={dim ? 0.45 : 1} />
      ))}
    </svg>
  );
}

/** The bucket a hover sits on, as a clock, and how long ago it was. */
function MinuteReadout({
  from,
  count,
  index,
  bucketMs,
}: {
  from: number;
  count: number;
  index: number;
  bucketMs: number;
}) {
  const at = new Date(from + index * bucketMs);
  const clock = at.toLocaleString(undefined, {
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
  const agoBuckets = count - 1 - index;
  const ago =
    bucketMs >= 3_600_000
      ? agoBuckets === 0
        ? "this hour"
        : agoBuckets === 1
          ? "1 h ago"
          : `${agoBuckets} h ago`
      : agoBuckets <= 0
        ? "this minute"
        : `${agoBuckets} min ago`;
  return (
    <div className="mt-1 flex items-baseline gap-2 text-lg font-semibold tracking-tight tabular">
      {clock}
      <span className="text-xs font-normal tracking-normal text-muted-foreground">{ago}</span>
    </div>
  );
}

/** One provider × model's chart: tokens in and out, a line each. */
function SeriesChart({
  series,
  color,
  onHover,
  active,
  pointsMax,
}: {
  series: ModelUsageSeries;
  color: string;
  onHover: (index: number | null) => void;
  active: number | null;
  /** The most points a chart draws; more are thinned to this. */
  pointsMax: number;
}) {
  const step = Math.ceil(series.points.length / pointsMax);
  const points = thinned(series.points, step);
  const count = points.length;
  const index = Math.max(0, Math.min(count - 1, active ?? count - 1));
  const at = points[index];
  return (
    <section
      className="grid gap-1.5"
      onPointerMove={(e) => {
        const box = e.currentTarget.getBoundingClientRect();
        const ratio = (e.clientX - box.left) / box.width;
        onHover(Math.min(count - 1, Math.max(0, Math.round(ratio * (count - 1)))));
      }}
      onPointerLeave={() => onHover(null)}
    >
      <div className="flex items-baseline justify-between gap-2">
        <span className="truncate text-xs font-medium" title={keyOf(series)}>
          {keyOf(series)}
        </span>
        <span className="shrink-0 text-[11px] text-muted-foreground tabular">
          {at
            ? `${formatCount(at.input_tokens)} in · ${formatCount(at.output_tokens)} out`
            : "—"}
        </span>
      </div>
      <div className="relative h-20 touch-pan-y">
        <Grid />
        <Segments values={points.map((p) => p?.input_tokens ?? null)} color={color} />
        <Segments values={points.map((p) => p?.output_tokens ?? null)} color={color} dim />
      </div>
    </section>
  );
}

/** The window's sums of one scope, as a table row's numbers. */
function UsageCells({ point, currency }: { point: UsagePoint; currency: string }) {
  return (
    <>
      <TableCell className="text-right tabular">{formatCount(point.requests)}</TableCell>
      <TableCell className="text-right tabular">{formatCount(point.input_tokens)}</TableCell>
      <TableCell className="text-right tabular">{formatCount(point.output_tokens)}</TableCell>
      <TableCell className="text-right tabular">{formatCount(point.cached_input_tokens)}</TableCell>
      <TableCell className="text-right tabular">
        {point.cost_estimated === null ? (
          <span className="text-muted-foreground">—</span>
        ) : (
          formatEstimated(point.cost_estimated, currency)
        )}
      </TableCell>
    </>
  );
}

/**
 * What the requests moved: totals since the gateway began, the window's
 * curve of tokens in and out per provider × model, and each model's sums,
 * with the worth the internal price list estimates for the models it prices.
 */
export function StatisticsPage() {
  const [minutes, setMinutes] = useState<number>(DEFAULT_MINUTES);
  const [active, setActive] = useState<number | null>(null);
  const [picked, setPicked] = useState<string[]>([]);
  const { data, isPending, isError, error } = useStatistics(minutes);

  const points = data?.points ?? [];
  const count = points.length;
  const bucketMs = (data?.bucket_minutes ?? 1) * 60_000;
  // Charts hover over thinned points; the readout speaks of real buckets.
  const step = Math.ceil(count / PLOT_POINTS_MAX) || 1;
  const index =
    active === null ? Math.max(0, count - 1) : Math.min(count - 1, active * step);
  const from = data ? Date.parse(data.from) : Number.NaN;
  const at = points[index];
  const models = data?.models ?? [];
  const shown = picked.length
    ? models.filter((series) => picked.includes(keyOf(series)))
    : models;

  return (
    <div className="grid gap-4">
      <PageHeader
        title="Statistics"
        description={
          data ? (
            <>
              Usage per model, worth as the price list estimates it ({data.currency}
              {data.seconds < minutes * 60
                ? ` · covered ${Math.round(data.seconds / 60)} min of the window`
                : ""}
              ).
            </>
          ) : (
            "Usage and estimated worth per provider and model."
          )
        }
        actions={
          <div className="flex items-center gap-1" role="group" aria-label="Window">
            {ranges.map((range) => (
              <button
                key={range.minutes}
                type="button"
                aria-pressed={minutes === range.minutes}
                onClick={() => {
                  setMinutes(range.minutes);
                  setActive(null);
                }}
                className={cn(
                  "rounded-full border px-2.5 py-1 text-xs transition-colors",
                  minutes === range.minutes
                    ? "border-border bg-muted/60 text-foreground"
                    : "border-transparent text-muted-foreground hover:bg-muted/40",
                )}
              >
                {range.label}
              </button>
            ))}
          </div>
        }
      />
      {isError && (
        <div className="rounded-lg border border-destructive/30 bg-destructive/5 p-3 text-sm">
          <p className="font-medium">Couldn't load the statistics</p>
          <p className="text-muted-foreground">{error instanceof Error ? error.message : null}</p>
        </div>
      )}
      <div className="grid grid-cols-2 gap-3 md:grid-cols-4">
        <StatCard
          label="Requests, window"
          icon={Activity}
          value={data && formatCount(models.reduce((n, m) => n + m.requests, 0))}
          hint={data && `${formatCount(data.total.requests)} since start`}
        />
        <StatCard
          label="Tokens in, window"
          icon={ArrowDownToLine}
          value={data && formatCount(models.reduce((n, m) => n + m.input_tokens, 0))}
          hint={data && `${formatCount(data.total.input_tokens)} since start`}
        />
        <StatCard
          label="Tokens out, window"
          icon={ArrowUpFromLine}
          value={data && formatCount(models.reduce((n, m) => n + m.output_tokens, 0))}
          hint={data && `${formatCount(data.total.output_tokens)} since start`}
        />
        <StatCard
          label="Estimated, window"
          icon={CircleDollarSign}
          value={
            data &&
            formatEstimated(
              models.reduce((n, m) => n + (m.cost_estimated ?? 0), 0),
              data.currency,
            )
          }
          hint={
            data &&
            (data.total.cost_estimated === null
              ? "since start: no priced model yet"
              : `${formatEstimated(data.total.cost_estimated, data.currency)} since start`)
          }
        />
      </div>

      <Card className="gap-0 px-5 py-4">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div>
            <div className="text-xs font-medium text-muted-foreground">
              Tokens, per{" "}
              {(data?.bucket_minutes ?? 1) > 1
                ? `${data?.bucket_minutes} minutes`
                : "minute"}
              , last {data?.minutes ?? minutes} minutes
            </div>
            {Number.isNaN(from) ? (
              <Skeleton className="mt-1 h-6 w-24" />
            ) : (
              <MinuteReadout from={from} count={count} index={index} bucketMs={bucketMs} />
            )}
          </div>
          <div className="flex flex-wrap items-center gap-1" role="group" aria-label="Models shown">
            <button
              type="button"
              aria-pressed={picked.length === 0}
              onClick={() => setPicked([])}
              className={cn(
                "rounded-full border px-2 py-0.5 text-[11px] transition-colors",
                picked.length === 0
                  ? "border-border bg-muted/60 text-foreground"
                  : "border-transparent text-muted-foreground hover:bg-muted/40",
              )}
            >
              All
            </button>
            {models.map((series, i) => {
              const key = keyOf(series);
              const color = palette[i % palette.length];
              const on = picked.includes(key);
              return (
                <button
                  key={key}
                  type="button"
                  aria-pressed={on}
                  title={on ? `Stop drawing ${key}` : `Draw ${key}`}
                  onClick={() => setPicked(on ? picked.filter((k) => k !== key) : [...picked, key])}
                  className={cn(
                    "flex items-center gap-1.5 rounded-full border px-2 py-0.5 text-[11px] transition-colors",
                    on
                      ? "border-border bg-muted/60 text-foreground"
                      : "border-transparent text-muted-foreground hover:bg-muted/40",
                  )}
                >
                  <span
                    aria-hidden
                    className="size-2 rounded-full"
                    style={{ background: on ? color : "currentColor" }}
                  />
                  {key}
                </button>
              );
            })}
          </div>
        </div>
        <CardContent className="px-0">
          {isPending ? (
            <Skeleton className="h-40 w-full" />
          ) : models.length === 0 ? (
            <p className="text-sm text-muted-foreground">
              No model served anything in this window, so there is nothing to plot.
            </p>
          ) : (
            <div className="grid gap-x-6 gap-y-5 pt-4 md:grid-cols-2">
              {shown.map((series) => (
                <SeriesChart
                  key={keyOf(series)}
                  series={series}
                  color={palette[models.indexOf(series) % palette.length]}
                  onHover={setActive}
                  active={active}
                  pointsMax={PLOT_POINTS_MAX}
                />
              ))}
            </div>
          )}
          {!isPending && models.length > 0 && (
            <div className="mt-2 flex justify-between text-[11px] text-muted-foreground tabular">
              <span>
                {(data?.bucket_minutes ?? 1) > 1
                  ? `${Math.round((data?.minutes ?? minutes) / 60)} h ago`
                  : `${data?.minutes ?? minutes} min ago`}
              </span>
              <span>{at ? `${formatCount(at.input_tokens)} in` : "—"}</span>
              <span>now</span>
            </div>
          )}
        </CardContent>
      </Card>

      <Card className="gap-4">
        <CardHeader className="px-4">
          <div className="text-base font-semibold">By provider and model</div>
          <p className="text-xs text-muted-foreground">
            The window's sums per provider × model, busiest last. Worth is the internal price
            list's estimate in the gateway's currency; a model none prices shows a dash, and the
            config-priced cost of a request is a different number, in the requests' own.
          </p>
        </CardHeader>
        {isPending ? (
          <CardContent className="px-4">
            <Skeleton className="h-24 w-full" />
          </CardContent>
        ) : (
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead>Provider</TableHead>
                <TableHead>Model</TableHead>
                <TableHead className="text-right">Requests</TableHead>
                <TableHead className="text-right">Tokens in</TableHead>
                <TableHead className="text-right">Tokens out</TableHead>
                <TableHead className="text-right">Cached in</TableHead>
                <TableHead className="text-right">Estimated</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {[...models].reverse().map((series) => (
                <TableRow key={keyOf(series)}>
                  <TableCell>{series.provider}</TableCell>
                  <TableCell className="font-medium">{series.model}</TableCell>
                  <UsageCells point={series} currency={data?.currency ?? "cny"} />
                </TableRow>
              ))}
              {models.length === 0 && !isError && (
                <TableRow>
                  <TableCell colSpan={7} className="text-muted-foreground">
                    Nothing moved through any model in this window.
                  </TableCell>
                </TableRow>
              )}
            </TableBody>
          </Table>
        )}
      </Card>

      {data && (
        <p className="text-xs text-muted-foreground">
          A point is a wall-clock minute; one without a finished request is a gap, not a zero.
          Error rate over the window:{" "}
          {formatPercent(
            models.reduce((n, m) => n + m.requests, 0)
              ? models.reduce((n, m) => n + m.errors, 0) / models.reduce((n, m) => n + m.requests, 0)
              : 0,
          )}
          .
        </p>
      )}
    </div>
  );
}
