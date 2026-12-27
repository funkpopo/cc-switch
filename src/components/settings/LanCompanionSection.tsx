import { useCallback, useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { useTranslation } from "react-i18next";
import {
  Check,
  Copy,
  Link2,
  Loader2,
  QrCode,
  RefreshCw,
  Smartphone,
  Trash2,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import {
  LAN_COMPANION_CHANGED_EVENT,
  lanCompanionApi,
  type LanCompanionStateView,
} from "@/lib/api/lanCompanion";
import { copyText } from "@/lib/clipboard";
import { toast } from "@/lib/toast";
import { extractErrorMessage } from "@/utils/errorUtils";

function formatPin(pin: string): string {
  return pin.length === 6 ? `${pin.slice(0, 3)} ${pin.slice(3)}` : pin;
}

function formatCountdown(expiresAt: number, nowMs: number): string {
  const secs = Math.max(0, Math.floor((expiresAt - nowMs) / 1000));
  const m = Math.floor(secs / 60);
  const s = secs % 60;
  return `${m}:${String(s).padStart(2, "0")}`;
}

function formatTime(ms?: number | null): string {
  if (!ms) return "—";
  try {
    return new Date(ms).toLocaleString();
  } catch {
    return "—";
  }
}

export function LanCompanionSection() {
  const { t } = useTranslation();
  const [state, setState] = useState<LanCompanionStateView | null>(null);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [deviceNameDraft, setDeviceNameDraft] = useState("");
  const [portDraft, setPortDraft] = useState("15722");
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [copiedKey, setCopiedKey] = useState<string | null>(null);

  const loadState = useCallback(async () => {
    try {
      const next = await lanCompanionApi.getState();
      setState(next);
      setDeviceNameDraft(next.deviceName);
      setPortDraft(String(next.port));
    } catch (error) {
      toast.error(extractErrorMessage(error));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void loadState();
    let unlisten: (() => void) | undefined;
    void listen(LAN_COMPANION_CHANGED_EVENT, () => {
      void loadState();
    }).then((fn) => {
      unlisten = fn;
    });
    return () => {
      unlisten?.();
    };
  }, [loadState]);

  useEffect(() => {
    if (!state?.pairing) return;
    const timer = window.setInterval(() => {
      const current = Date.now();
      setNowMs(current);
      if (state.pairing && current >= state.pairing.expiresAt) {
        void loadState();
      }
    }, 1000);
    return () => window.clearInterval(timer);
  }, [loadState, state?.pairing]);

  const handleCopy = async (key: string, text: string) => {
    try {
      await copyText(text);
      setCopiedKey(key);
      window.setTimeout(() => {
        setCopiedKey((prev) => (prev === key ? null : prev));
      }, 1500);
    } catch (error) {
      toast.error(extractErrorMessage(error));
    }
  };

  const handleToggle = async (enabled: boolean) => {
    setSaving(true);
    try {
      const parsedPort = Number.parseInt(portDraft, 10);
      const next = await lanCompanionApi.updateConfig({
        enabled,
        port: Number.isFinite(parsedPort) ? parsedPort : undefined,
        deviceName: deviceNameDraft.trim() || undefined,
      });
      setState(next);
      setDeviceNameDraft(next.deviceName);
      setPortDraft(String(next.port));
    } catch (error) {
      toast.error(extractErrorMessage(error));
    } finally {
      setSaving(false);
    }
  };

  const handleSaveEndpoint = async () => {
    if (!state) return;
    const parsedPort = Number.parseInt(portDraft, 10);
    if (!Number.isFinite(parsedPort) || parsedPort < 1024 || parsedPort > 65535) {
      toast.error(
        t("settings.lanCompanion.invalidPort", {
          defaultValue: "端口号需在 1024–65535 之间",
        }),
      );
      return;
    }
    setSaving(true);
    try {
      const next = await lanCompanionApi.updateConfig({
        enabled: state.enabled,
        port: parsedPort,
        deviceName: deviceNameDraft.trim() || state.deviceName,
      });
      setState(next);
      toast.success(
        t("settings.lanCompanion.saved", { defaultValue: "已保存" }),
      );
    } catch (error) {
      toast.error(extractErrorMessage(error));
    } finally {
      setSaving(false);
    }
  };

  const handleStartPairing = async () => {
    setSaving(true);
    try {
      const next = await lanCompanionApi.startPairing();
      setNowMs(Date.now());
      setState(next);
    } catch (error) {
      toast.error(extractErrorMessage(error));
    } finally {
      setSaving(false);
    }
  };

  const handleCancelPairing = async () => {
    setSaving(true);
    try {
      const next = await lanCompanionApi.cancelPairing();
      setState(next);
    } catch (error) {
      toast.error(extractErrorMessage(error));
    } finally {
      setSaving(false);
    }
  };

  const handleRevoke = async (clientId: string) => {
    setSaving(true);
    try {
      const next = await lanCompanionApi.revokeDevice(clientId);
      setState(next);
    } catch (error) {
      toast.error(extractErrorMessage(error));
    } finally {
      setSaving(false);
    }
  };

  if (loading || !state) {
    return (
      <div className="flex items-center gap-2 py-4 text-body text-fg-2">
        <Loader2 className="h-4 w-4 animate-spin" />
        <span>
          {t("settings.lanCompanion.loading", {
            defaultValue: "正在加载…",
          })}
        </span>
      </div>
    );
  }

  const endpointDirty =
    deviceNameDraft.trim() !== state.deviceName ||
    portDraft.trim() !== String(state.port);

  return (
    <div className="flex flex-col gap-5">
      {/* Enable toggle + live status */}
      <div className="flex items-center justify-between gap-4">
        <div className="min-w-0">
          <div className="flex items-center gap-2">
            <Smartphone className="h-4 w-4 text-fg-2" />
            <span className="text-body font-medium text-fg-1">
              {t("settings.lanCompanion.enable", {
                defaultValue: "开启手机连接",
              })}
            </span>
            {state.enabled && (
              <span
                className={
                  state.running
                    ? "rounded-full bg-emerald-500/15 px-2 py-0.5 text-[11px] font-medium text-emerald-700 dark:text-emerald-300"
                    : "rounded-full bg-amber-500/15 px-2 py-0.5 text-[11px] font-medium text-amber-700 dark:text-amber-300"
                }
              >
                {state.running
                  ? t("settings.lanCompanion.running", {
                      defaultValue: "运行中",
                    })
                  : t("settings.lanCompanion.stopped", {
                      defaultValue: "未运行",
                    })}
              </span>
            )}
          </div>
          <p className="mt-1 text-caption text-fg-2">
            {t("settings.lanCompanion.description", {
              defaultValue:
                "在同一局域网下，用手机查看账号额度与用量统计（只读）。",
            })}
          </p>
        </div>
        <Switch
          checked={state.enabled}
          disabled={saving}
          onCheckedChange={(checked) => void handleToggle(checked)}
        />
      </div>

      {state.bindError && (
        <div className="rounded-control border border-danger/30 bg-danger/10 px-3 py-2 text-caption text-danger-text">
          {state.bindError}
        </div>
      )}

      {/* Device name / Port / LAN IPs */}
      <div className="grid grid-cols-1 gap-3 sm:grid-cols-[1fr_140px_auto] sm:items-end">
        <div>
          <label className="mb-1 block text-caption text-fg-2">
            {t("settings.lanCompanion.deviceName", {
              defaultValue: "本机名称",
            })}
          </label>
          <Input
            value={deviceNameDraft}
            disabled={saving}
            onChange={(e) => setDeviceNameDraft(e.target.value)}
            placeholder="CC-Switch-Desktop"
          />
        </div>
        <div>
          <label className="mb-1 block text-caption text-fg-2">
            {t("settings.lanCompanion.port", { defaultValue: "端口" })}
          </label>
          <Input
            type="number"
            min={1024}
            max={65535}
            disabled={saving}
            value={portDraft}
            onChange={(e) => setPortDraft(e.target.value)}
          />
        </div>
        <Button
          variant="neutral"
          size="regular"
          disabled={saving || !endpointDirty}
          onClick={() => void handleSaveEndpoint()}
        >
          {t("common.save", { defaultValue: "保存" })}
        </Button>
      </div>

      {state.lanIps.length > 0 && (
        <div className="flex flex-wrap items-center gap-2 text-caption text-fg-2">
          <span>
            {t("settings.lanCompanion.lanAddresses", {
              defaultValue: "本机地址：",
            })}
          </span>
          {state.lanIps.map((ip) => {
            const addr = `${ip}:${state.port}`;
            return (
              <button
                key={addr}
                type="button"
                onClick={() => void handleCopy(addr, addr)}
                className="inline-flex items-center gap-1 rounded-full border border-border bg-background px-2.5 py-0.5 font-mono text-[11px] text-fg-1 hover:bg-muted"
              >
                <span>{addr}</span>
                {copiedKey === addr ? (
                  <Check className="h-3 w-3 text-emerald-600" />
                ) : (
                  <Copy className="h-3 w-3 text-fg-3" />
                )}
              </button>
            );
          })}
        </div>
      )}

      {/* Pairing section */}
      {state.enabled && (
        <div className="rounded-panel border border-border bg-background/60 p-4">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex items-center gap-2">
              <QrCode className="h-4 w-4 text-fg-2" />
              <span className="text-body font-medium text-fg-1">
                {t("settings.lanCompanion.pairingTitle", {
                  defaultValue: "配对手机",
                })}
              </span>
            </div>
            {state.pairing ? (
              <div className="flex items-center gap-2">
                <Button
                  variant="neutral"
                  size="compact"
                  disabled={saving}
                  onClick={() => void handleStartPairing()}
                >
                  <RefreshCw className="h-3.5 w-3.5" />
                  {t("settings.lanCompanion.refreshPin", {
                    defaultValue: "刷新配对码",
                  })}
                </Button>
                <Button
                  variant="neutral"
                  size="compact"
                  disabled={saving}
                  onClick={() => void handleCancelPairing()}
                >
                  {t("settings.lanCompanion.closePairing", {
                    defaultValue: "关闭",
                  })}
                </Button>
              </div>
            ) : (
              <Button
                variant="solid"
                size="compact"
                disabled={saving || !state.running}
                onClick={() => void handleStartPairing()}
              >
                <QrCode className="h-3.5 w-3.5" />
                {t("settings.lanCompanion.startPairing", {
                  defaultValue: "获取配对码",
                })}
              </Button>
            )}
          </div>

          {state.pairing ? (
            <div className="mt-4 flex flex-col items-start gap-4 sm:flex-row sm:items-center">
              <div className="flex flex-1 flex-col gap-2">
                <div className="font-mono text-3xl font-bold tracking-[0.18em] text-fg-1">
                  {formatPin(state.pairing.pin)}
                </div>
                <div className="text-caption text-fg-2">
                  {t("settings.lanCompanion.pinHint", {
                    defaultValue:
                      "用手机扫码或输入 6 位配对码（{{time}} 后失效）",
                    time: formatCountdown(state.pairing.expiresAt, nowMs),
                  })}
                </div>
                <div>
                  <Button
                    variant="neutral"
                    size="compact"
                    onClick={() =>
                      void handleCopy("uri", state.pairing!.pairingUri)
                    }
                  >
                    {copiedKey === "uri" ? (
                      <Check className="h-3.5 w-3.5 text-emerald-600" />
                    ) : (
                      <Link2 className="h-3.5 w-3.5" />
                    )}
                    {t("settings.lanCompanion.copyLink", {
                      defaultValue: "复制连接链接",
                    })}
                  </Button>
                </div>
              </div>
              <div className="shrink-0 overflow-hidden rounded-lg border border-border bg-white p-2 shadow-sm">
                <svg
                  width={148}
                  height={148}
                  viewBox={`0 0 ${state.pairing.qrSize} ${state.pairing.qrSize}`}
                  shapeRendering="crispEdges"
                  role="img"
                  aria-label={t("settings.lanCompanion.qrLabel", {
                    defaultValue: "手机配对二维码",
                  })}
                >
                  <rect width="100%" height="100%" fill="#FFFFFF" />
                  <path d={state.pairing.qrSvgPath} fill="#111111" />
                </svg>
              </div>
            </div>
          ) : (
            <p className="mt-2 text-caption text-fg-2">
              {t("settings.lanCompanion.pairingIdle", {
                defaultValue:
                  "点击「获取配对码」，用手机扫码或输入数字码即可连接。",
              })}
            </p>
          )}
        </div>
      )}

      {/* Trusted devices */}
      <div className="flex flex-col gap-2">
        <div className="flex items-center gap-2 text-body font-medium text-fg-1">
          <Smartphone className="h-4 w-4 text-fg-2" />
          <span>
            {t("settings.lanCompanion.trustedDevices", {
              defaultValue: "已连接手机",
            })}
          </span>
          <span className="text-caption text-fg-3">
            ({state.trustedDevices.length})
          </span>
        </div>

        {state.trustedDevices.length === 0 ? (
          <div className="rounded-control border border-dashed border-border px-3 py-3 text-caption text-fg-3">
            {t("settings.lanCompanion.noDevices", {
              defaultValue: "暂未配对手机",
            })}
          </div>
        ) : (
          <div className="divide-y divide-border overflow-hidden rounded-control border border-border">
            {state.trustedDevices.map((dev) => (
              <div
                key={dev.clientId}
                className="flex items-center justify-between gap-3 px-3 py-2.5"
              >
                <div className="min-w-0">
                  <div className="flex items-center gap-2">
                    <span className="truncate text-body font-medium text-fg-1">
                      {dev.clientName}
                    </span>
                    {dev.platform && (
                      <span className="rounded bg-muted px-1.5 py-0.5 text-[10px] uppercase text-fg-2">
                        {dev.platform}
                      </span>
                    )}
                  </div>
                  <div className="text-caption text-fg-3">
                    {t("settings.lanCompanion.lastSeen", {
                      defaultValue: "最近活跃：{{time}}",
                      time: formatTime(dev.lastSeenAt ?? dev.pairedAt),
                    })}
                  </div>
                </div>
                <Button
                  variant="neutral"
                  size="compact"
                  disabled={saving}
                  onClick={() => void handleRevoke(dev.clientId)}
                >
                  <Trash2 className="h-3.5 w-3.5" />
                  {t("settings.lanCompanion.revoke", { defaultValue: "移除" })}
                </Button>
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}
