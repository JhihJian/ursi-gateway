import { screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { Route, Routes } from "react-router";
import type { RequestRecord } from "@/lib/api";
import { json, renderApp, serve } from "@/test/render";
import { RequestsPage } from "./requests";
import { RequestDetailSheet } from "./request-detail";

const record: RequestRecord = {
  id: "r_1",
  started_at: "2026-10-10T12:00:00.000Z",
  method: "POST",
  path: "/v1/chat/completions",
  format: "openai-chat",
  kind: "chat",
  model: "model-a",
  provider: "openai",
  status: 200,
  duration_ms: 100,
  ttfb_ms: 50,
  stream: false,
  usage: null,
  error: null,
};

describe("RequestsPage clients", () => {
  it("shows a Client column and a client filter when records carry clients", async () => {
    serve({
      "GET /ui/api/requests": () =>
        json({ requests: [{ ...record, client: "ci" }, { ...record, id: "r_2", model: "model-b", client: "web" }] }),
    });
    renderApp(<RequestsPage />);
    expect(await screen.findByText("model-b")).toBeInTheDocument();
    expect(screen.getByRole("columnheader", { name: "Client" })).toBeInTheDocument();
    expect(screen.getByText("ci")).toBeInTheDocument();
    expect(screen.getByLabelText("Client")).toBeInTheDocument();
  });

  it("filters by the client in the URL", async () => {
    serve({
      "GET /ui/api/requests": () =>
        json({ requests: [{ ...record, client: "ci" }, { ...record, id: "r_2", model: "model-b", client: "web" }] }),
    });
    renderApp(<RequestsPage />, "/?client=web");
    expect(await screen.findByText("model-b")).toBeInTheDocument();
    expect(screen.queryByText("model-a")).not.toBeInTheDocument();
  });

  it("leaves the column and filter out without client keys", async () => {
    serve({ "GET /ui/api/requests": () => json({ requests: [record] }) });
    renderApp(<RequestsPage />);
    expect(await screen.findByText("model-a")).toBeInTheDocument();
    expect(screen.queryByRole("columnheader", { name: "Client" })).not.toBeInTheDocument();
    expect(screen.queryByLabelText("Client")).not.toBeInTheDocument();
  });
});

describe("RequestDetailSheet headers", () => {
  const renderDetail = () =>
    renderApp(
      <Routes>
        <Route path="/requests/:id" element={<RequestDetailSheet />} />
      </Routes>,
      "/requests/r_1",
    );

  it("shows the request's headers as recorded", async () => {
    serve({
      "GET /ui/api/requests": () => json({ requests: [] }),
      "GET /ui/api/requests/r_1": () =>
        json({
          ...record,
          headers: [
            ["content-type", "application/json"],
            ["authorization", "…"],
            ["user-agent", "opencode/1.2"],
          ],
        }),
    });
    renderDetail();
    expect(await screen.findByText("Headers")).toBeInTheDocument();
    expect(screen.getByText("content-type")).toBeInTheDocument();
    expect(screen.getByText("application/json")).toBeInTheDocument();
    // The redacted value shows as the gateway recorded it.
    expect(screen.getByText("…")).toBeInTheDocument();
    expect(screen.getByText("user-agent")).toBeInTheDocument();
  });

  it("leaves the section out without headers", async () => {
    serve({
      "GET /ui/api/requests": () => json({ requests: [] }),
      "GET /ui/api/requests/r_1": () => json(record),
    });
    renderDetail();
    expect(await screen.findByText("Timing")).toBeInTheDocument();
    expect(screen.queryByText("Headers")).not.toBeInTheDocument();
  });
});
