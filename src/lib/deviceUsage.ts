import type {
  DeviceUsageRow,
  DeviceUsageTotals,
} from "@/lib/api/usageDeviceSync";

export interface DeviceUsageDay extends DeviceUsageTotals {
  date: string;
}

export function usageDateKey(timestamp: number): string {
  const date = new Date(timestamp);
  const month = String(date.getMonth() + 1).padStart(2, "0");
  const day = String(date.getDate()).padStart(2, "0");
  return `${date.getFullYear()}-${month}-${day}`;
}

export function summarizeDeviceUsage(
  rows: DeviceUsageRow[],
  filter: { since?: string; until?: string; app?: string; model?: string },
): { totals: DeviceUsageTotals; days: DeviceUsageDay[] } {
  const totals = { requests: 0, tokens: 0, costUsd: 0 };
  const days = new Map<string, DeviceUsageDay>();
  for (const row of rows) {
    if (
      (filter.since && row.date < filter.since) ||
      (filter.until && row.date > filter.until) ||
      (filter.app && row.app !== filter.app) ||
      (filter.model && row.model !== filter.model)
    ) {
      continue;
    }
    const day = days.get(row.date) ?? {
      date: row.date,
      requests: 0,
      tokens: 0,
      costUsd: 0,
    };
    day.requests += row.requests;
    day.tokens += row.tokens;
    day.costUsd += row.costUsd;
    days.set(day.date, day);
    totals.requests += row.requests;
    totals.tokens += row.tokens;
    totals.costUsd += row.costUsd;
  }
  return {
    totals,
    days: [...days.values()].sort((a, b) => b.date.localeCompare(a.date)),
  };
}
