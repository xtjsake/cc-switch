import { QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { expect, it, vi } from "vitest";
import { CursorUsageSync } from "@/components/usage/CursorUsageSync";
import { createTestQueryClient } from "../utils/testQueryClient";
import { server } from "../msw/server";

it("connects a Cursor session, refreshes the account and pauses polling", async () => {
  const calls: string[] = [];
  const onSynced = vi.fn();
  const status = (
    enabled: boolean,
    lastSyncAt: number | null = null,
    lastEventCount: number | null = null,
  ) => HttpResponse.json({ enabled, lastSyncAt, lastEventCount, error: null });

  server.use(
    http.post("http://tauri.local/get_cursor_live_usage", () => status(false)),
    http.post("http://tauri.local/connect_cursor_usage", () => {
      calls.push("connect");
      return status(true);
    }),
    http.post("http://tauri.local/refresh_cursor_usage", () => {
      calls.push("refresh");
      return status(true, 1_798_000_000, 0);
    }),
    http.post("http://tauri.local/disable_cursor_usage", () => {
      calls.push("disable");
      return status(false, 1_798_000_000);
    }),
  );

  render(
    <QueryClientProvider client={createTestQueryClient()}>
      <CursorUsageSync onSynced={onSynced} />
    </QueryClientProvider>,
  );

  const user = userEvent.setup();
  const login = screen.getByRole("button", { name: "usage.cursor.connect" });
  await waitFor(() => expect(login).toBeEnabled());
  await user.click(login);
  expect(await screen.findByRole("status")).toHaveTextContent(
    "usage.cursor.waitingForSignIn",
  );
  await user.click(
    await screen.findByRole("button", { name: "usage.cursor.refresh" }),
  );
  expect(screen.getByRole("status")).toHaveTextContent("usage.cursor.lastSync");
  expect(screen.getByRole("status")).toHaveTextContent("usage.cursor.noEvents");
  expect(onSynced).toHaveBeenCalledOnce();
  await user.click(
    screen.getByRole("button", { name: "usage.cursor.disable" }),
  );
  await waitFor(() =>
    expect(
      screen.queryByRole("button", { name: "usage.cursor.refresh" }),
    ).not.toBeInTheDocument(),
  );
  expect(calls).toEqual(["connect", "refresh", "disable"]);
});
