import type { TFunction } from "i18next";

export interface FormatInstallSourceOptions {
  tool?: string;
  variant?: "pill" | "badge";
}

/**
 * 将后端返回的安装来源码映射为用户可读的来源标签。
 * - `pill`: 主行名称旁的紧凑徽章（认不出 `system` 时不显示，避免噪声）
 * - `badge`: 展开列表 / 升级确认 / 卸载确认里的详细来源徽章
 */
export function formatInstallSourceLabel(
  source: string,
  t: TFunction,
  options?: FormatInstallSourceOptions,
): string | undefined {
  const variant = options?.variant ?? "badge";
  const tool = options?.tool;

  switch (source) {
    case "desktop":
      if (tool === "opencode") return "OpenCode Desktop";
      if (tool === "agy") return "Antigravity Desktop";
      return t("appsPage.sourceDesktop");
    case "npm":
      return "npm";
    case "nvm":
      return variant === "pill" ? "npm" : "npm (nvm)";
    case "volta":
      return variant === "pill" ? "npm" : "npm (Volta)";
    case "fnm":
      return variant === "pill" ? "npm" : "npm (fnm)";
    case "mise":
      return variant === "pill" ? "npm" : "npm (mise)";
    case "pnpm":
      return "pnpm";
    case "bun":
      return "bun";
    case "homebrew":
      return "Homebrew";
    case "scoop":
      return "Scoop";
    case "pip":
      return "pip";
    case "wsl":
      return "WSL";
    case "native":
      return t("appsPage.sourceStandalone");
    case "system":
      return variant === "pill" ? undefined : t("appsPage.sourceSystem");
    default:
      return variant === "pill" ? undefined : source;
  }
}

/** 为 `ToolInstallRow` 的来源徽章提供语义色调，方便一眼区分桌面端、npm 系与独立/系统安装。 */
export function installSourceBadgeTone(source: string): string {
  switch (source) {
    case "desktop":
      return "bg-primary/10 text-primary";
    case "npm":
    case "nvm":
    case "volta":
    case "fnm":
    case "mise":
    case "pnpm":
    case "bun":
      return "bg-surface text-fg-1";
    default:
      return "bg-surface text-fg-2";
  }
}
