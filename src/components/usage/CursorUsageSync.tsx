import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import { Loader2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { useTauriEvent } from "@/hooks/useTauriEvent";
import { usageApi } from "@/lib/api/usage";
import { getLocaleFromLanguage } from "./format";

const queryKey = ["cursor-live-usage"] as const;

export function CursorUsageSync({ onSynced }: { onSynced: () => void }) {
  const { t, i18n } = useTranslation();
  const client = useQueryClient();
  const status = useQuery({
    queryKey,
    queryFn: usageApi.getCursorLiveUsage,
  });
  const action = useMutation({
    mutationFn: (command: "connect" | "refresh" | "disable") => {
      if (command === "connect") return usageApi.connectCursorUsage();
      if (command === "refresh") return usageApi.refreshCursorUsage();
      return usageApi.disableCursorUsage();
    },
    onSuccess: (result, command) => {
      client.setQueryData(queryKey, result);
      if (command === "refresh" && result.lastSyncAt && !result.error) {
        onSynced();
      }
    },
  });
  useTauriEvent("cursor-live-usage-updated", () => {
    void client.invalidateQueries({ queryKey });
  });

  const failure = action.error ?? status.error ?? status.data?.error;
  const disabled = action.isPending || status.isPending;
  const time = status.data?.lastSyncAt;
  const locale = getLocaleFromLanguage(i18n.resolvedLanguage ?? i18n.language);

  return (
    <div className="flex flex-col gap-2">
      <p className="m-0 text-caption text-fg-2">
        {t("usage.cursor.liveInstructions")}
      </p>
      <div className="flex flex-wrap gap-2">
        <Button
          type="button"
          size="compact"
          variant={status.data?.enabled ? "neutral" : "solid"}
          disabled={disabled}
          onClick={() => action.mutate("connect")}
        >
          {action.isPending && action.variables === "connect" && (
            <Loader2
              aria-hidden="true"
              className="h-4 w-4 motion-safe:animate-spin"
            />
          )}
          {t("usage.cursor.connect")}
        </Button>
        {status.data?.enabled && (
          <>
            <Button
              type="button"
              size="compact"
              variant="neutral"
              disabled={disabled}
              onClick={() => action.mutate("refresh")}
            >
              {action.isPending && action.variables === "refresh" && (
                <Loader2
                  aria-hidden="true"
                  className="h-4 w-4 motion-safe:animate-spin"
                />
              )}
              {t("usage.cursor.refresh")}
            </Button>
            <Button
              type="button"
              size="compact"
              variant="quiet"
              disabled={disabled}
              onClick={() => action.mutate("disable")}
            >
              {t("usage.cursor.disable")}
            </Button>
          </>
        )}
      </div>
      {status.data?.enabled && time != null && (
        <p className="m-0 text-caption text-fg-2" role="status">
          {t("usage.cursor.lastSync", {
            time: new Date(time * 1000).toLocaleString(locale),
          })}
          {status.data.lastEventCount === 0 && (
            <span className="block">{t("usage.cursor.noEvents")}</span>
          )}
        </p>
      )}
      {status.data?.enabled && time == null && failure == null && (
        <p className="m-0 text-caption text-fg-2" role="status">
          {t("usage.cursor.waitingForSignIn")}
        </p>
      )}
      {failure != null && (
        <p className="m-0 break-words text-body text-danger" role="alert">
          {String(failure)}
        </p>
      )}
    </div>
  );
}
