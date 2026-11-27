import { Fragment, useState, type ReactNode } from "react";
import {
  Activity,
  ArrowDownToLine,
  ArrowUpFromLine,
  ChevronDown,
  ChevronRight,
  CircleDollarSign,
} from "lucide-react";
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

/** One measure of one series, drawn as a line where its bucket holds a point. */
function Segments({ values, color, dim }: { values: (number | null)[]; color: string; dim?: boolean }) {
  const count = values.length;
  const at = (i: number) => (count > 1 ? (i * 100) / (count - 1) : 50);
  const peak = Math.max(0.0001, ...values.map((v) => v ?? 0));
  const y = (v: number) => 38 - 34 * Math.min(1, v / peak);
  // Runs of consecutive held buckets draw as one line. A run of one has no
  // line to show it, so it gets a small round dot instead.
  const runs: { x: number; y: number }[][] = [];
  let current: { x: number; y: number }[] = [];
  values.forEach((value, i) => {
    if (value === null) {
      if (current.length) runs.push(current);
      current = [];
      return;
    }
    current.push({ x: at(i), y: y(value) });
  });
  if (current.length) runs.push(current);
  return (
    <svg
      viewBox="0 0 100 40"
      preserveAspectRatio="none"
      className="absolute inset-0 h-full w-full overflow-visible"
      aria-hidden
    >
      {runs
        .filter((run) => run.length > 1)
        .map((run, i) => (
          <path
            key={i}
            d={run.map((p, j) => `${j ? "L" : "M"}${p.x.toFixed(2)},${p.y.toFixed(2)}`).join("")}
            fill="none"
            stroke={color}
            strokeOpacity={dim ? 0.45 : 1}
            strokeWidth="1.5"
            strokeLinejoin="round"
            strokeLinecap="round"
            vectorEffect="non-scaling-stroke"
          />
        ))}
      {runs
        .filter((run) => run.length === 1)
        .map((run, i) => (
          <path
            key={`dot-${i}`}
            d={`M${run[0].x.toFixed(2)},${run[0].y.toFixed(2)} l0.0001,0`}
            fill="none"
            stroke={color}
            strokeOpacity={dim ? 0.45 : 1}
            strokeWidth="3"
            strokeLinecap="round"
            vectorEffect="non-scaling-stroke"
          />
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

/** What the chart draws: everything, one provider, or one model. */
type Focus =
  | { kind: "all" }
  | { kind: "provider"; provider: string }
  | { kind: "model"; key: string };

/** The page opens showing every provider together. */
const FOCUS_ALL: Focus = { kind: "all" };

/** The rows a focus speaks of: everything, a provider's, or one model's. */
function rowsOf(focus: Focus, models: ModelUsageSeries[]): ModelUsageSeries[] {
  if (focus.kind === "model") return models.filter((m) => keyOf(m) === focus.key);
  if (focus.kind === "provider") return models.filter((m) => m.provider === focus.provider);
  return models;
}

/** The window's sum of a field over some rows. */
const sumOf = (rows: ModelUsageSeries[], field: "requests" | "input_tokens" | "output_tokens") =>
  rows.reduce((n, row) => n + row[field], 0);

/** The window's priced sum over some rows; unpriced rows add nothing. */
const sumEstimated = (rows: ModelUsageSeries[]) =>
  rows.reduce((n, row) => n + (row.cost_estimated ?? 0), 0);

/** A scope's sums, as the four cards read them. */
function scopeTotals(focus: Focus, models: ModelUsageSeries[]) {
  const rows = rowsOf(focus, models);
  return {
    rows,
    requests: sumOf(rows, "requests"),
    input: sumOf(rows, "input_tokens"),
    output: sumOf(rows, "output_tokens"),
    estimated: sumEstimated(rows),
  };
}

/** The bucket-wise sum of some series; a bucket none of them holds is a gap. */
function summed(series: (UsagePoint | null)[][]): (UsagePoint | null)[] {
  const count = Math.max(0, ...series.map((points) => points.length));
  const add = (a: UsagePoint, b: UsagePoint): UsagePoint => ({
    requests: a.requests + b.requests,
    errors: a.errors + b.errors,
    input_tokens: a.input_tokens + b.input_tokens,
    output_tokens: a.output_tokens + b.output_tokens,
    cached_input_tokens: a.cached_input_tokens + b.cached_input_tokens,
    cache_write_input_tokens: a.cache_write_input_tokens + b.cache_write_input_tokens,
    cost_estimated: (a.cost_estimated ?? 0) + (b.cost_estimated ?? 0),
  });
  return Array.from({ length: count }, (_, i) => {
    const held = series
      .map((points) => points[i] ?? null)
      .filter((p): p is UsagePoint => p !== null);
    return held.length ? held.reduce(add) : null;
  });
}

/** A round scope button: the aggregate, a provider, or one model. */
function ScopeChip({
  on,
  onClick,
  dot,
  children,
}: {
  on: boolean;
  onClick: () => void;
  dot?: string;
  children: ReactNode;
}) {
  return (
    <button
      type="button"
      aria-pressed={on}
      onClick={onClick}
      className={cn(
        "flex items-center gap-1.5 rounded-full border px-2 py-0.5 text-[11px] transition-colors",
        on
          ? "border-border bg-muted/60 text-foreground"
          : "border-transparent text-muted-foreground hover:bg-muted/40",
      )}
    >
      {dot && (
        <span
          aria-hidden
          className="size-2 rounded-full"
          style={{ background: on ? dot : "currentColor" }}
        />
      )}
      {children}
    </button>
  );
}

/** The focused scope's chart: tokens in and out, a line each. */
function SeriesChart({
  label,
  color,
  points,
  onHover,
  active,
  pointsMax,
}: {
  label: string;
  color: string;
  points: (UsagePoint | null)[];
  onHover: (index: number | null) => void;
  active: number | null;
  /** The most points a chart draws; more are thinned to this. */
  pointsMax: number;
}) {
  const step = Math.ceil(points.length / pointsMax);
  const drawn = thinned(points, step);
  const count = drawn.length;
  const index = Math.max(0, Math.min(count - 1, active ?? count - 1));
  const at = drawn[index];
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
        <span className="truncate text-sm font-medium" title={label}>
          {label}
        </span>
        <span className="shrink-0 text-[11px] text-muted-foreground tabular">
          {at
            ? `${formatCount(at.input_tokens)} in · ${formatCount(at.output_tokens)} out`
            : "—"}
        </span>
      </div>
      <div className="relative h-40 touch-pan-y">
        <Grid />
        <Segments values={drawn.map((p) => p?.input_tokens ?? null)} color={color} />
        <Segments values={drawn.map((p) => p?.output_tokens ?? null)} color={color} dim />
      </div>
    </section>
  );
}

/** A table's group-of-models row: the scope's sums, expandable. */
function TreeRow({
  label,
  rows,
  open,
  onToggle,
  onPick,
  currency,
  picked,
}: {
  label: string;
  rows: ModelUsageSeries[];
  open: boolean;
  onToggle: () => void;
  onPick: () => void;
  currency: string;
  picked: boolean;
}) {
  return (
    <TableRow
      className={cn("cursor-pointer", picked && "bg-muted/50")}
      onClick={onPick}
    >
      <TableCell>
        <span className="flex items-center gap-1">
          <button
            type="button"
            aria-label={open ? `Hide ${label}'s models` : `Show ${label}'s models`}
            onClick={(e) => {
              e.stopPropagation();
              onToggle();
            }}
          >
            {open ? (
              <ChevronDown className="size-3.5 text-muted-foreground" />
            ) : (
              <ChevronRight className="size-3.5 text-muted-foreground" />
            )}
          </button>
          <button
            type="button"
            className="hover:underline"
            title={`Chart ${label} as a whole`}
            onClick={(e) => {
              e.stopPropagation();
              onPick();
            }}
          >
            {label}
          </button>
        </span>
      </TableCell>
      <TableCell className="text-xs text-muted-foreground">
        {rows.length} model{rows.length === 1 ? "" : "s"}
      </TableCell>
      <UsageCells point={pointOf(rows)} currency={currency} />
    </TableRow>
  );
}

/** The sum of some rows, as a point. */
function pointOf(rows: ModelUsageSeries[]): UsagePoint {
  return {
    requests: sumOf(rows, "requests"),
    errors: rows.reduce((n, row) => n + row.errors, 0),
    input_tokens: sumOf(rows, "input_tokens"),
    output_tokens: sumOf(rows, "output_tokens"),
    cached_input_tokens: rows.reduce((n, row) => n + row.cached_input_tokens, 0),
    cache_write_input_tokens: rows.reduce((n, row) => n + row.cache_write_input_tokens, 0),
    cost_estimated: sumEstimated(rows) || null,
  };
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
  const [focus, setFocus] = useState<Focus>(FOCUS_ALL);
  // Which providers have their models unfolded in the table.
  const [openProviders, setOpenProviders] = useState<string[]>([]);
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

  // What the chart draws: everything summed, one provider's rows summed,
  // or one model's own curve. A scope with no row shows an empty chart.
  const scopeOf = (scope: Focus): { label: string; points: (UsagePoint | null)[] } => {
    if (scope.kind === "model") {
      const series = models.find((m) => keyOf(m) === scope.key);
      return { label: scope.key, points: series?.points ?? [] };
    }
    if (scope.kind === "provider") {
      const rows = models.filter((m) => m.provider === scope.provider);
      return {
        label: scope.provider,
        points: summed(rows.map((m) => m.points)),
      };
    }
    return { label: "All providers", points: summed(models.map((m) => m.points)) };
  };
  const totals = scopeTotals(focus, models);
  const scope = scopeOf(focus);
  const scopeColor =
    focus.kind === "model"
      ? palette[models.findIndex((m) => keyOf(m) === focus.key) % palette.length]
      : focus.kind === "provider"
        ? palette[models.findIndex((m) => m.provider === focus.provider) % palette.length]
        : "#2563eb";
  const providers = [...new Set(models.map((m) => m.provider))];

  const pick = (next: Focus) => {
    setFocus(next);
    setActive(null);
  };
  const toggleProvider = (provider: string) =>
    setOpenProviders((open) =>
      open.includes(provider) ? open.filter((p) => p !== provider) : [...open, provider],
    );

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
          value={data && formatCount(totals.requests)}
          hint={data && `${formatCount(data.total.requests)} since start`}
        />
        <StatCard
          label="Tokens in, window"
          icon={ArrowDownToLine}
          value={data && formatCount(totals.input)}
          hint={data && `${formatCount(data.total.input_tokens)} since start`}
        />
        <StatCard
          label="Tokens out, window"
          icon={ArrowUpFromLine}
          value={data && formatCount(totals.output)}
          hint={data && `${formatCount(data.total.output_tokens)} since start`}
        />
        <StatCard
          label="Estimated, window"
          icon={CircleDollarSign}
          value={data && formatEstimated(totals.estimated, data.currency)}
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
          <div className="flex flex-wrap items-center gap-1" role="group" aria-label="Scope shown">
            <ScopeChip on={focus.kind === "all"} onClick={() => pick(FOCUS_ALL)}>
              All
            </ScopeChip>
            {providers.map((provider) => {
              const i = models.findIndex((m) => m.provider === provider);
              return (
                <ScopeChip
                  key={provider}
                  on={focus.kind === "provider" && focus.provider === provider}
                  onClick={() =>
                    pick(
                      focus.kind === "provider" && focus.provider === provider
                        ? FOCUS_ALL
                        : { kind: "provider", provider },
                    )
                  }
                  dot={palette[i % palette.length]}
                >
                  {provider}
                </ScopeChip>
              );
            })}
            {models.map((series) => {
              const key = keyOf(series);
              const i = models.indexOf(series);
              return (
                <ScopeChip
                  key={key}
                  on={focus.kind === "model" && focus.key === key}
                  onClick={() =>
                    pick(
                      focus.kind === "model" && focus.key === key
                        ? FOCUS_ALL
                        : { kind: "model", key },
                    )
                  }
                  dot={palette[i % palette.length]}
                >
                  {key}
                </ScopeChip>
              );
            })}
          </div>
        </div>
        <CardContent className="px-0">
          {isPending ? (
            <Skeleton className="h-48 w-full" />
          ) : (
            <SeriesChart
              label={scope.label}
              color={scopeColor}
              points={scope.points}
              onHover={setActive}
              active={active}
              pointsMax={PLOT_POINTS_MAX}
            />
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
              {providers
                .map((provider) => ({
                  provider,
                  rows: [...models.filter((m) => m.provider === provider)].reverse(),
                }))
                .map(({ provider, rows }) => {
                  const open = openProviders.includes(provider);
                  const providerPicked =
                    focus.kind === "provider" && focus.provider === provider;
                  return (
                    <Fragment key={provider}>
                      <TreeRow
                        label={provider}
                        rows={rows}
                        open={open}
                        onToggle={() => toggleProvider(provider)}
                        onPick={() => {
                          // Naming a provider charts it and unfolds its models.
                          if (!open) toggleProvider(provider);
                          pick(providerPicked ? FOCUS_ALL : { kind: "provider", provider });
                        }}
                        currency={data?.currency ?? "cny"}
                        picked={providerPicked}
                      />
                      {open &&
                        rows.map((series) => {
                          const picked = focus.kind === "model" && focus.key === keyOf(series);
                          return (
                            <TableRow
                              key={keyOf(series)}
                              className={cn("cursor-pointer", picked && "bg-muted/50")}
                              onClick={() =>
                                pick(picked ? FOCUS_ALL : { kind: "model", key: keyOf(series) })
                              }
                            >
                              <TableCell />
                              <TableCell className="pl-6 font-medium">{series.model}</TableCell>
                              <UsageCells point={series} currency={data?.currency ?? "cny"} />
                            </TableRow>
                          );
                        })}
                    </Fragment>
                  );
                })}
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
