import { invoke } from "@tauri-apps/api/core";

export interface DeviceUsageTotals {
  requests: number;
  tokens: number;
  costUsd: number;
}

export interface DeviceUsageRow extends DeviceUsageTotals {
  date: string;
  app: string;
  model: string;
}

export interface DeviceUsageSnapshot {
  deviceId: string;
  deviceName: string;
  uploadedAt: number;
  rows: DeviceUsageRow[];
}

export interface DeviceUsageSyncState {
  webdavConfigured: boolean;
  enabled: boolean;
  deviceId: string | null;
  deviceName: string | null;
  lastSyncAt: number | null;
  devices: Record<string, DeviceUsageSnapshot>;
  unavailableDevices: string[];
  error: string | null;
}

export const usageDeviceSyncApi = {
  status: () => invoke<DeviceUsageSyncState>("get_usage_device_sync"),
  configure: (enabled: boolean, name: string) =>
    invoke<void>("set_usage_device_sync", { enabled, name }),
  sync: () => invoke<DeviceUsageSyncState>("sync_usage_devices"),
};
