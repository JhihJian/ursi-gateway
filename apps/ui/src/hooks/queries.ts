import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useSyncExternalStore } from "react";
import { toast } from "sonner";
import { api, getGatewayKey, subscribeGatewayKey, type Kind, type ProviderModelsSave, type Providers } from "@/lib/api";
import { describeError } from "@/lib/query-client";

export const queryKeys = {
  overview: ["overview"] as const,
  providers: ["providers"] as const,
  clients: ["clients"] as const,
  routes: ["routes"] as const,
  requests: ["requests"] as const,
  request: (id: string) => ["request", id] as const,
  models: ["models"] as const,
  config: ["config"] as const,
};

export function useOverview() {
  return useQuery({
    queryKey: queryKeys.overview,
    queryFn: ({ signal }) => api.overview(signal),
    refetchInterval: 5000,
  });
}

export function useConfig() {
  return useQuery({
    queryKey: queryKeys.config,
    queryFn: ({ signal }) => api.config(signal),
  });
}

export function useProviders() {
  return useQuery({
    queryKey: queryKeys.providers,
    queryFn: ({ signal }) => api.providers(signal),
    refetchInterval: 10_000,
  });
}

/** Each provider's numbers, a point a minute, for the last `minutes`. */
export function useProviderSeries(minutes: number) {
  return useQuery({
    queryKey: [...queryKeys.providers, "series", minutes],
    queryFn: ({ signal }) => api.providerSeries(minutes, signal),
    refetchInterval: 30_000,
  });
}

/** What the requests moved, worth and all, over the last `minutes` minutes. */
export function useStatistics(minutes: number) {
  return useQuery({
    queryKey: ["statistics", minutes] as const,
    queryFn: ({ signal }) => api.statistics(minutes, signal),
    refetchInterval: 30_000,
  });
}

/** Each client key's requests and what they spent. */
export function useClients() {
  return useQuery({
    queryKey: queryKeys.clients,
    queryFn: ({ signal }) => api.clients(signal),
    refetchInterval: 10_000,
  });
}

/** The MCP servers with who uses them; refreshed for their counts. */
export function useMcpOverview() {
  return useQuery({
    queryKey: ["mcp-overview"] as const,
    queryFn: ({ signal }) => api.mcpOverview(signal),
    refetchInterval: 10_000,
  });
}

/**
 * The tools server `name` lists, asked only when `enabled`: asking may start
 * a stdio server. The gateway keeps a list a minute; `refresh` asks anew.
 */
export function useMcpTools(name: string, enabled: boolean) {
  return useQuery({
    queryKey: ["mcp-tools", name] as const,
    queryFn: ({ signal }) => api.mcpTools(name, false, signal),
    enabled,
    staleTime: 60_000,
    retry: false,
  });
}

/** The provider's models as its vendor lists them just now, each with whether the gateway exposes it. */
export function useProviderModels(name: string, open: boolean) {
  return useQuery({
    queryKey: ["provider-models", name] as const,
    queryFn: ({ signal }) => api.providerModels(name, signal),
    enabled: open && name.length > 0,
    staleTime: 0,
    retry: false,
  });
}

/** Writes the provider's model filter into the config file, then reloads to apply it. */
export function useSaveProviderModels(name: string) {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: async (save: ProviderModelsSave) => {
      await api.saveProviderModels(name, save);
      return api.reload();
    },
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ["provider-models", name] });
      queryClient.invalidateQueries({ queryKey: queryKeys.models });
      queryClient.invalidateQueries({ queryKey: queryKeys.config });
    },
  });
}

/**
 * Switches a provider on or off: written into the config file, then reloaded
 * to apply it, so its models, routes and defaults follow. Shown at once,
 * put back if the gateway refuses.
 */
export function useSwitchProvider(name: string) {
  const queryClient = useQueryClient();
  const set = (enabled: boolean) => (data: Providers | undefined) =>
    data && { ...data, providers: data.providers.map((p) => (p.name === name ? { ...p, enabled } : p)) };
  return useMutation({
    mutationFn: async (enabled: boolean) => {
      await api.setProviderEnabled(name, enabled);
      return api.reload();
    },
    onMutate: (enabled) => queryClient.setQueryData<Providers>(queryKeys.providers, set(enabled)),
    onError: (error, enabled) => {
      queryClient.setQueryData<Providers>(queryKeys.providers, set(!enabled));
      toast.error(`Couldn't switch ${name} ${enabled ? "on" : "off"}`, { description: describeError(error) });
    },
    onSuccess: (_reloaded, enabled) => {
      toast.success(`${name} switched ${enabled ? "on" : "off"} and reloaded`);
      // What follows from the switch: the models listed, the routes, the file.
      for (const queryKey of [queryKeys.models, queryKeys.routes, queryKeys.config, ["provider-models", name]]) {
        queryClient.invalidateQueries({ queryKey });
      }
    },
    onSettled: () => queryClient.invalidateQueries({ queryKey: queryKeys.providers }),
  });
}

/** The routes; `live` refetches them for each candidate's latest record. */
export function useRoutes(live = false) {
  return useQuery({
    queryKey: queryKeys.routes,
    queryFn: ({ signal }) => api.routes(signal),
    refetchInterval: live ? 5000 : false,
  });
}

/** Where a request for `model` of `kind` would go now; idle without a model. */
export function useExplain(model: string, kind: string, client?: string) {
  return useQuery({
    queryKey: ["explain", model, kind, client ?? ""] as const,
    queryFn: ({ signal }) => api.explain({ model, kind, client }, signal),
    enabled: model.length > 0,
    placeholderData: (previous) => previous,
  });
}

/** Every model /v1/models lists, routes among them. */
export function useAllModels() {
  return useQuery({
    queryKey: queryKeys.models,
    queryFn: ({ signal }) => api.models(signal),
    staleTime: 60_000,
  });
}

/**
 * Models from /v1/models that serve `kind`. `kind` on a model is an optional
 * extension: when the gateway reports none, every model is taken to be a chat
 * model, as /v1/models lists for OpenAI.
 */
export function useModels(kind: Kind) {
  return useQuery({
    queryKey: queryKeys.models,
    queryFn: ({ signal }) => api.models(signal),
    staleTime: 60_000,
    select: (models) =>
      models.some((m) => m.kind !== undefined)
        ? models.filter((m) => m.kind === kind)
        : kind === "chat"
          ? models
          : [],
  });
}

export function useGatewayKey(): string | null {
  return useSyncExternalStore(subscribeGatewayKey, getGatewayKey, () => null);
}
