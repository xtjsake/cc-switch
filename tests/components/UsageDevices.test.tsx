import { QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { expect, it } from "vitest";
import { UsageDevices } from "@/components/usage/UsageDevices";
import type { DeviceUsageSyncState } from "@/lib/api/usageDeviceSync";
import { usageDateKey } from "@/lib/deviceUsage";
import { server } from "../msw/server";
import { createTestQueryClient } from "../utils/testQueryClient";

it("opts into NAS sync and shows totals for all devices or a single device", async () => {
  const requestBodies: unknown[] = [];
  let status: DeviceUsageSyncState = {
    webdavConfigured: true,
    enabled: false,
    deviceId: null,
    deviceName: null,
    lastSyncAt: null,
    devices: {},
    unavailableDevices: [],
    error: null,
  };
  const makeSnapshot = (id: string, name: string, tokens: number) => ({
    deviceId: id,
    deviceName: name,
    uploadedAt: 1,
    rows: [
      {
        date: usageDateKey(Date.now()),
        app: "codex",
        model: "gpt",
        requests: 1,
        tokens,
        costUsd: 0.25,
      },
    ],
  });
  server.use(
    http.post("http://tauri.local/get_usage_device_sync", () =>
      HttpResponse.json(status),
    ),
    http.post(
      "http://tauri.local/set_usage_device_sync",
      async ({ request }) => {
        requestBodies.push(await request.json());
        status = {
          ...status,
          enabled: true,
          deviceId: "laptop",
          deviceName: "Laptop",
        };
        return HttpResponse.json(null);
      },
    ),
    http.post("http://tauri.local/sync_usage_devices", () => {
      status = {
        ...status,
        lastSyncAt: 1,
        devices: {
          laptop: makeSnapshot("laptop", "Laptop", 100),
          desktop: makeSnapshot("desktop", "Desktop", 200),
        },
      };
      return HttpResponse.json(status);
    }),
  );

  render(
    <QueryClientProvider client={createTestQueryClient()}>
      <UsageDevices />
    </QueryClientProvider>,
  );
  const user = userEvent.setup();
  const nameInput = screen.getByRole("textbox");
  await waitFor(() => expect(nameInput).toBeEnabled());
  await user.type(nameInput, "Laptop");
  await user.click(
    screen.getByRole("button", { name: "usage.devices.enable" }),
  );
  const total = await screen.findByRole("row", {
    name: /^usage.devices.total/,
  });
  expect(within(total).getByRole("cell", { name: "300" })).toBeVisible();
  expect(requestBodies).toEqual([{ enabled: true, name: "Laptop" }]);
  await user.selectOptions(
    screen.getByRole("combobox", { name: "usage.devices.device" }),
    "desktop",
  );
  expect(within(total).getByRole("cell", { name: "200" })).toBeVisible();
});
