import { invoke } from "@tauri-apps/api/core";

export interface LanPairingSessionView {
  pin: string;
  expiresAt: number;
  failedAttempts: number;
  maxAttempts: number;
  pairingUri: string;
  qrSize: number;
  qrSvgPath: string;
}

export interface LanTrustedDeviceView {
  clientId: string;
  clientName: string;
  platform: string;
  pairedAt: number;
  lastSeenAt?: number | null;
}

export interface LanCompanionStateView {
  enabled: boolean;
  running: boolean;
  bindError?: string | null;
  port: number;
  deviceId: string;
  deviceName: string;
  lanIps: string[];
  pairing?: LanPairingSessionView | null;
  trustedDevices: LanTrustedDeviceView[];
}

export const LAN_COMPANION_CHANGED_EVENT = "lan-companion-changed";

export const lanCompanionApi = {
  getState: () => invoke<LanCompanionStateView>("lan_companion_get_state"),
  updateConfig: (params: {
    enabled: boolean;
    port?: number;
    deviceName?: string;
  }) => invoke<LanCompanionStateView>("lan_companion_update_config", params),
  startPairing: () =>
    invoke<LanCompanionStateView>("lan_companion_start_pairing"),
  cancelPairing: () =>
    invoke<LanCompanionStateView>("lan_companion_cancel_pairing"),
  revokeDevice: (clientId: string) =>
    invoke<LanCompanionStateView>("lan_companion_revoke_device", { clientId }),
};
