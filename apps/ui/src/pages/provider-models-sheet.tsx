import { useQueryClient } from "@tanstack/react-query";
import { CircleAlert, CircleCheck, Copy, RefreshCw, Search } from "lucide-react";
import { useMemo, useState } from "react";
import { toast } from "sonner";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import {
  Sheet,
  SheetContent,
  SheetDescription,
  SheetHeader,
  SheetTitle,
} from "@/components/ui/sheet";
import { Skeleton } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import { useProviderModels, useSaveProviderModels } from "@/hooks/queries";
import { type ProviderModelCard, type ProviderModels } from "@/lib/api";
import { formatAgo, formatCount, formatMs, formatPrice } from "@/lib/format";
import { describeError } from "@/lib/query-client";

/** The `[providers.NAME.models]` table a read-only config's drawer offers to copy. */
function tomlSnippet(name: string, include: string[], exclude: string[]): string {
  const list = (values: string[]) => `[${values.map((v) => JSON.stringify(v)).join(", ")}]`;
  return [
    `[providers.${JSON.stringify(name)}.models]`,
    `include = ${list(include)}`,
    `exclude = ${list(exclude)}`,
  ].join("\n");
}

/**
 * The provider's models as its vendor lists them now, each switch set to
 * whether the config exposes it. Saving writes the checked ids as
 * `models.include` into the config file and reloads; an exclude of its own
 * passes through untouched. Filtering is of the catalog, not of access: a
 * call naming `provider/model` outright still reaches its provider.
 */
export function ProviderModelsSheet({
  name,
  configWritable,
  onClose,
}: {
  name: string;
  /** False when the config comes from the environment or elsewhere: no saving, copy TOML instead. */
  configWritable: boolean;
  onClose: () => void;
}) {
  const [open, setOpen] = useState(true);
  const close = () => {
    setOpen(false);
    // Wait for the slide-out before unmounting the sheet's content.
    setTimeout(onClose, 300);
  };
  return (
    <Sheet open={open} onOpenChange={(next) => !next && close()}>
      <SheetContent className="w-full gap-0 overflow-y-auto sm:max-w-xl">
        <SheetHeader className="pb-4">
          <SheetTitle className="text-base">
            Models of <span className="font-mono">{name}</span>
          </SheetTitle>
          <SheetDescription>
            Asked of its vendor just now. Filtering hides a model from /v1/models and
            auto-matching, it is not access control: a call naming the model still goes through.
          </SheetDescription>
        </SheetHeader>
        <ModelsList name={name} configWritable={configWritable} onClose={close} />
      </SheetContent>
    </Sheet>
  );
}

function ModelsList({
  name,
  configWritable,
  onClose,
}: {
  name: string;
  configWritable: boolean;
  onClose: () => void;
}) {
  const queryClient = useQueryClient();
  const { data, error, isPending, isFetching, refetch } = useProviderModels(name, true);
  const save = useSaveProviderModels(name);

  // Which models the drawer has checked or unchecked, by id; every model it
  // hasn't touched shows, and saves, as the provider's answer says.
  const [edits, setEdits] = useState<Map<string, boolean>>(new Map());
  const [query, setQuery] = useState("");
  const models = useMemo(() => data?.models ?? [], [data]);
  const checked = (id: string) => edits.get(id) ?? models.find((m) => m.id === id)?.included ?? false;
  const setChecked = (id: string, next: boolean) => setEdits((prev) => new Map(prev).set(id, next));

  const refresh = () => {
    void refetch().then(() => queryClient.invalidateQueries({ queryKey: ["provider-models", name] }));
  };

  const q = query.trim().toLowerCase();
  const shown = useMemo(
    () => models.filter((m) => !q || m.id.toLowerCase().includes(q)).sort((a, b) => a.id.localeCompare(b.id)),
    [models, q],
  );
  const includedCount = models.filter((m) => checked(m.id)).length;

  const onSave = () => {
    // The UI produces only `include` (the checked ids; none checked means
    // none exposed); the config's own exclude passes through untouched.
    const include = models.filter((m) => checked(m.id)).map((m) => m.id);
    save.mutate(
      { include, exclude: data?.exclude ?? [] },
      {
        onSuccess: () => {
          toast.success(`Saved the models of ${name} and reloaded`);
          onClose();
        },
        onError: (e) => toast.error(`Couldn't save the models of ${name}`, { description: describeError(e) }),
      },
    );
  };

  if (error) {
    return (
      <div role="alert" className="grid gap-2 px-4 pb-4 text-sm">
        <p className="flex items-start gap-2 text-destructive">
          <CircleAlert className="mt-0.5 size-4 shrink-0" />
          <span className="min-w-0 break-words">{describeError(error)}</span>
        </p>
        <Button variant="outline" size="sm" className="justify-self-start" onClick={refresh}>
          <RefreshCw /> Try again
        </Button>
      </div>
    );
  }
  if (isPending || !data) {
    return (
      <div className="grid gap-2 px-4 pb-4">
        <Skeleton className="h-8" />
        <Skeleton className="h-8" />
        <Skeleton className="h-8" />
      </div>
    );
  }
  return (
    <div className="grid gap-0 pb-4">
      <div className="flex flex-wrap items-center gap-2 px-4 pb-3">
        <Button variant="outline" size="sm" className="h-8" onClick={refresh} disabled={isFetching}>
          <RefreshCw className={isFetching ? "animate-spin" : ""} />
          Sync
        </Button>
        <span className="text-xs text-muted-foreground">
          {models.length} models · listed in {formatMs(data.took_ms)} · {formatAgo(data.asked_at)}
        </span>
        <Badge variant="secondary" className="font-normal">
          {includedCount} of {models.length} exposed
        </Badge>
        {searching(q, models.length, shown.length, setQuery)}
      </div>
      {filterSummary(data)}
      <div className="max-h-[32rem] divide-y overflow-y-auto border-y">
        {shown.map((m) => (
          <ModelRow
            key={m.id}
            model={m}
            checked={checked(m.id)}
            disabled={!configWritable || save.isPending}
            onChecked={(next) => setChecked(m.id, next)}
          />
        ))}
        {!shown.length && <p className="px-4 py-3 text-sm text-muted-foreground">No model matches.</p>}
      </div>
      <div className="flex items-center gap-2 px-4 pt-3">
        {configWritable ? (
          <>
            <Button size="sm" onClick={onSave} disabled={save.isPending}>
              {save.isPending ? "Saving…" : `Save ${includedCount} of ${models.length}`}
            </Button>
            <span className="text-xs text-muted-foreground">
              Writes gateway.toml and reloads; the config's own exclude globs stay as they are.
            </span>
          </>
        ) : (
          <ReadOnlyHint name={name} data={data} edits={edits} />
        )}
      </div>
    </div>
  );
}

function searching(
  q: string,
  total: number,
  shown: number,
  setQuery: (q: string) => void,
) {
  if (total <= 8) return null;
  return (
    <div className="relative ml-auto w-full sm:w-48">
      <Search className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-muted-foreground" />
      <Input
        type="search"
        value={q}
        onChange={(e) => setQuery(e.target.value)}
        placeholder={shown ? "Search models" : ""}
        aria-label="Search models"
        className="h-8 pl-8"
      />
    </div>
  );
}

function filterSummary(data: ProviderModels) {
  if (!data.include.length && !data.exclude.length) return null;
  const one = (label: string, globs: string[]) =>
    globs.length > 0 && (
      <span className="flex min-w-0 items-center gap-1">
        {label}:
        {globs.slice(0, 3).map((g) => (
          <code key={g} className="rounded bg-muted px-1 py-0.5 text-[11px]">
            {g}
          </code>
        ))}
        {globs.length > 3 && <span className="text-muted-foreground">+{globs.length - 3}</span>}
      </span>
    );
  return (
    <p className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1 px-4 pb-2 text-xs text-muted-foreground">
      {one("config include", data.include)}
      {one("config exclude", data.exclude)}
    </p>
  );
}

function ModelRow({
  model: m,
  checked,
  disabled,
  onChecked,
}: {
  model: ProviderModelCard;
  checked: boolean;
  disabled: boolean;
  onChecked: (next: boolean) => void;
}) {
  return (
    <label className="flex cursor-pointer items-center gap-3 px-4 py-2 hover:bg-muted/40 has-disabled:cursor-default">
      <span className="grid min-w-0 flex-1 gap-0.5">
        <span className={`flex min-w-0 items-center gap-2 font-mono text-[13px] ${checked ? "" : "text-muted-foreground"}`}>
          <span className="truncate">{m.id}</span>
          {m.kind && <Badge variant="outline" className="h-4 shrink-0 px-1 text-[10px] font-normal">{m.kind}</Badge>}
        </span>
        <span className="flex flex-wrap gap-x-3 text-xs text-muted-foreground">
          {m.context_window != null && <span>{formatCount(m.context_window)} context</span>}
          {m.max_output_tokens != null && <span>{formatCount(m.max_output_tokens)} max output</span>}
          {m.pricing && <span>{formatPrice(m.pricing)} / M tok</span>}
          {m.capabilities?.map((c) => (
            <span key={c}>{c}</span>
          ))}
        </span>
      </span>
      <Switch size="sm" checked={checked} disabled={disabled} onCheckedChange={onChecked}
        aria-label={`Expose ${m.id}`} />
    </label>
  );
}

function ReadOnlyHint({
  name,
  data,
  edits,
}: {
  name: string;
  data: ProviderModels;
  edits: Map<string, boolean>;
}) {
  const [copied, setCopied] = useState(false);
  const include = data.models
    .filter((m) => edits.get(m.id) ?? m.included)
    .map((m) => m.id);
  const snippet = tomlSnippet(name, include, data.exclude);
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(snippet);
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    } catch {
      toast.error("Couldn't copy to the clipboard");
    }
  };
  return (
    <>
      <Button size="sm" variant="outline" onClick={copy}>
        {copied ? <CircleCheck className="text-emerald-600 dark:text-emerald-400" /> : <Copy />}
        {copied ? "Copied" : "Copy TOML snippet"}
      </Button>
      <span className="text-xs text-muted-foreground">
        The config doesn't come from a file, so the gateway can't edit it; paste the snippet into gateway.toml
        yourself.
      </span>
    </>
  );
}
