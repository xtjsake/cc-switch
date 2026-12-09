import { useMemo, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import { RefreshCw } from "lucide-react";
import { APP_DISPLAY_NAME } from "@/components/shell/AppGlyph";
import { Button } from "@/components/ui/button";
import { Input, fieldClass } from "@/components/ui/input";
import { useTauriEvent } from "@/hooks/useTauriEvent";
import { usageDeviceSyncApi } from "@/lib/api/usageDeviceSync";
import type { AppId } from "@/lib/api/types";
import { summarizeDeviceUsage, usageDateKey } from "@/lib/deviceUsage";
import { getUsageRangePresetLabel, resolveUsageRange } from "@/lib/usageRange";
import { cn } from "@/lib/utils";
import type { UsageDisplaySettings } from "@/types";
import {
  fmtInt,
  formatMoney,
  getLocaleFromLanguage,
  resolveMoneyDisplay,
} from "./format";

const queryKey = ["usage-device-sync"] as const;
const ranges = ["today", "7d", "30d", "all"] as const;
type DeviceRange = (typeof ranges)[number];

const fieldLabel = "flex min-w-0 flex-col gap-1 text-caption text-fg-2";
const selectClass = cn(fieldClass, "h-control min-w-32 pe-7");
const headingCell = "whitespace-nowrap px-4 py-2 font-medium";
const valueCell = "whitespace-nowrap px-4 py-2 text-end tabular-nums";

export function UsageDevices({
  usageDisplay,
}: {
  usageDisplay?: UsageDisplaySettings;
}) {
  const { t, i18n } = useTranslation();
  const client = useQueryClient();
  const query = useQuery({ queryKey, queryFn: usageDeviceSyncApi.status });
  const state = query.data;
  const [name, setName] = useState<string>();
  const [deviceId, setDeviceId] = useState("");
  const [app, setApp] = useState("");
  const [model, setModel] = useState("");
  const [range, setRange] = useState<DeviceRange>("30d");

  useTauriEvent("usage-device-sync-updated", () => {
    void client.invalidateQueries({ queryKey });
  });

  const sync = useMutation({
    mutationFn: usageDeviceSyncApi.sync,
    onSuccess: (result) => client.setQueryData(queryKey, result),
  });

  const configure = useMutation({
    mutationFn: (enabled: boolean) =>
      usageDeviceSyncApi.configure(enabled, name ?? state?.deviceName ?? ""),
    onSuccess: async (_, enabled) => {
      setName(undefined);
      await client.invalidateQueries({ queryKey });
      if (enabled) sync.mutate();
    },
  });
  const busy = sync.isPending || configure.isPending;
  const locale = getLocaleFromLanguage(i18n.language);
  const money = resolveMoneyDisplay(usageDisplay);
  const deviceName = name ?? state?.deviceName ?? "";
  const snapshots = useMemo(
    () =>
      Object.values(state?.devices ?? {}).sort((a, b) =>
        a.deviceName.localeCompare(b.deviceName, locale),
      ),
    [state?.devices, locale],
  );
  const selected = snapshots.find((item) => item.deviceId === deviceId);
  const rows = useMemo(
    () => (selected ? selected.rows : snapshots.flatMap((item) => item.rows)),
    [selected, snapshots],
  );
  const apps = useMemo(
    () => [...new Set(rows.map((row) => row.app))].sort(),
    [rows],
  );
  const activeApp = apps.includes(app) ? app : "";
  const models = useMemo(
    () =>
      [
        ...new Set(
          rows
            .filter((row) => !activeApp || row.app === activeApp)
            .map((row) => row.model),
        ),
      ].sort(),
    [rows, activeApp],
  );
  const activeModel = models.includes(model) ? model : "";
  const dates = resolveUsageRange({ preset: range });
  const since =
    range === "all" ? undefined : usageDateKey(dates.startDate * 1000);
  const until =
    range === "all" ? undefined : usageDateKey(dates.endDate * 1000);
  const { totals, days } = useMemo(
    () =>
      summarizeDeviceUsage(rows, {
        since,
        until,
        app: activeApp,
        model: activeModel,
      }),
    [rows, since, until, activeApp, activeModel],
  );

  const error = query.error ?? configure.error ?? sync.error ?? state?.error;

  return (
    <div
      id="main-content"
      className="flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto scroll-stable px-6 py-5"
    >
      <section className="shrink-0 rounded-panel border border-border bg-surface p-4">
        <p className="m-0 text-body text-fg-2">
          {t("usage.devices.description")}
        </p>
        <div className="mt-4 flex flex-wrap items-end gap-3">
          <label className={cn(fieldLabel, "w-56")}>
            {t("usage.devices.name")}
            <Input
              value={deviceName}
              placeholder={t("usage.devices.defaultName")}
              maxLength={64}
              disabled={!state || busy}
              onChange={(event) => setName(event.target.value)}
            />
          </label>
          {state?.enabled ? (
            <>
              <Button
                variant="neutral"
                disabled={
                  !state.webdavConfigured ||
                  busy ||
                  deviceName.trim() === "" ||
                  deviceName === state.deviceName
                }
                onClick={() => configure.mutate(true)}
              >
                {t("common.save")}
              </Button>
              <Button
                variant="quiet"
                disabled={busy}
                onClick={() => configure.mutate(false)}
              >
                {t("usage.devices.disable")}
              </Button>
              <Button
                variant="solid"
                disabled={!state.webdavConfigured || busy}
                onClick={() => sync.mutate()}
              >
                <RefreshCw
                  aria-hidden="true"
                  className={cn(
                    "h-3.5 w-3.5",
                    sync.isPending && "motion-safe:animate-spin",
                  )}
                />
                {t("usage.devices.syncNow")}
              </Button>
            </>
          ) : (
            <Button
              variant="solid"
              disabled={!state?.webdavConfigured || busy}
              onClick={() => configure.mutate(true)}
            >
              {t("usage.devices.enable")}
            </Button>
          )}
        </div>
        {state && !state.webdavConfigured && (
          <p className="mb-0 mt-3 text-body text-fg-2">
            {t("usage.devices.webdavRequired")}
          </p>
        )}
        {state?.lastSyncAt != null && state.enabled && (
          <p className="mb-0 mt-3 text-caption text-fg-2" role="status">
            {t("usage.devices.lastSync", {
              time: new Date(state.lastSyncAt * 1000).toLocaleString(locale),
            })}
          </p>
        )}
        {error != null && (
          <p
            className="mb-0 mt-3 break-words text-body text-danger"
            role="alert"
          >
            {String(error)}
          </p>
        )}
        {Boolean(state?.unavailableDevices.length) && (
          <p className="mb-0 mt-3 text-body text-danger" role="alert">
            {t("usage.devices.partial", {
              count: state?.unavailableDevices.length,
            })}
          </p>
        )}
      </section>

      {state?.enabled && state.webdavConfigured && (
        <section className="shrink-0 overflow-hidden rounded-panel border border-border bg-surface">
          <div className="flex flex-wrap gap-3 border-b border-border p-4">
            <label className={fieldLabel}>
              {t("usage.devices.device")}
              <select
                className={selectClass}
                value={selected?.deviceId ?? ""}
                onChange={(event) => {
                  setDeviceId(event.target.value);
                  setApp("");
                  setModel("");
                }}
              >
                <option value="">{t("usage.devices.all")}</option>
                {snapshots.map((item) => (
                  <option key={item.deviceId} value={item.deviceId}>
                    {item.deviceId === state.deviceId
                      ? t("usage.devices.local", { name: item.deviceName })
                      : item.deviceName}
                  </option>
                ))}
              </select>
            </label>
            <label className={fieldLabel}>
              {t("usage.devices.period")}
              <select
                className={selectClass}
                value={range}
                onChange={(event) =>
                  setRange(event.target.value as DeviceRange)
                }
              >
                {ranges.map((preset) => (
                  <option key={preset} value={preset}>
                    {getUsageRangePresetLabel(preset, t)}
                  </option>
                ))}
              </select>
            </label>
            <label className={fieldLabel}>
              {t("usage.devices.app")}
              <select
                className={selectClass}
                value={activeApp}
                onChange={(event) => {
                  setApp(event.target.value);
                  setModel("");
                }}
              >
                <option value="">{t("usage.presetAll")}</option>
                {apps.map((id) => (
                  <option key={id} value={id}>
                    {id === "cursor"
                      ? "Cursor"
                      : (APP_DISPLAY_NAME[id as AppId] ?? id)}
                  </option>
                ))}
              </select>
            </label>
            <label className={cn(fieldLabel, "max-w-64")}>
              {t("usage.model")}
              <select
                className={selectClass}
                value={activeModel}
                onChange={(event) => setModel(event.target.value)}
              >
                <option value="">{t("usage.presetAll")}</option>
                {models.map((id) => (
                  <option key={id} value={id}>
                    {id}
                  </option>
                ))}
              </select>
            </label>
          </div>
          {snapshots.length > 0 && (
            <p className="m-0 px-4 py-3 text-caption text-fg-2">
              {selected
                ? t("usage.devices.uploaded", {
                    time: new Date(selected.uploadedAt * 1000).toLocaleString(
                      locale,
                    ),
                  })
                : t("usage.devices.totalsNote")}
            </p>
          )}
          {apps.includes("cursor") &&
            (!activeApp || activeApp === "cursor") && (
              <p className="m-0 px-4 pb-3 text-caption text-fg-2">
                {t("usage.cursor.deviceNote")}
              </p>
            )}
          {days.length === 0 ? (
            <p className="m-0 px-4 pb-4 pt-3 text-body text-fg-2">
              {t(
                snapshots.length
                  ? "usage.devices.noUsage"
                  : "usage.devices.noSnapshots",
              )}
            </p>
          ) : (
            <div className="overflow-x-auto">
              <table className="w-full border-collapse text-body">
                <thead className="border-y border-border bg-subtle text-fg-2">
                  <tr>
                    <th scope="col" className={cn(headingCell, "text-start")}>
                      {t("usage.devices.date")}
                    </th>
                    <th scope="col" className={cn(headingCell, "text-end")}>
                      {t("usage.totalRequests")}
                    </th>
                    <th scope="col" className={cn(headingCell, "text-end")}>
                      {t("usage.realTotal")}
                    </th>
                    <th scope="col" className={cn(headingCell, "text-end")}>
                      {t("usage.totalCost")}
                    </th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-border">
                  <tr className="font-semibold">
                    <th scope="row" className="px-4 py-2 text-start">
                      {t("usage.devices.total")}
                    </th>
                    <td className={valueCell}>
                      {fmtInt(totals.requests, locale)}
                    </td>
                    <td className={valueCell}>
                      {fmtInt(totals.tokens, locale)}
                    </td>
                    <td className={valueCell}>
                      {formatMoney(totals.costUsd, 4, money)}
                    </td>
                  </tr>
                  {days.map((day) => (
                    <tr key={day.date}>
                      <th
                        scope="row"
                        className="px-4 py-2 text-start font-normal tabular-nums"
                      >
                        {day.date}
                      </th>
                      <td className={valueCell}>
                        {fmtInt(day.requests, locale)}
                      </td>
                      <td className={valueCell}>
                        {fmtInt(day.tokens, locale)}
                      </td>
                      <td className={valueCell}>
                        {formatMoney(day.costUsd, 4, money)}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </section>
      )}
    </div>
  );
}
