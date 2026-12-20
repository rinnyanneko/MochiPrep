export type UpdateChannel = 'stable' | 'dev';

export interface Build {
  version: string;
  commit: string | null;
}

export interface LauncherStatus extends Build {
  installedChannel: UpdateChannel;
  phase: 'idle' | 'checking' | 'downloading' | 'ready' | 'installing' | 'waitingForStable' | 'error';
  candidate: (Build & { id: string }) | null;
  progress: number | null;
  error: string | null;
  packageManaged: boolean;
}

export interface LauncherSettings {
  port: number;
  autostart: boolean;
  checkUpdates: boolean;
  desktopNotifications: boolean;
  updateChannel: UpdateChannel;
  installedChannel: UpdateChannel;
  devAvailable: boolean;
}

type LauncherCommand = 'interface_status' | 'interface_quit'
  | 'interface_get_settings' | 'interface_save_settings'
  | 'interface_check_update' | 'interface_install_update'
  | 'interface_restart' | 'interface_disarm' | 'interface_test_notification';

export function launcherInvoke() {
  return (window as Window & {
    __TAURI__?: { core?: { invoke: <T>(command: LauncherCommand, args?: Record<string, unknown>) => Promise<T> } };
  }).__TAURI__?.core?.invoke;
}

export function commitUrl(sha: string | null) {
  return sha && /^[a-f0-9]{40}$/.test(sha)
    ? `https://github.com/rinnyanneko/MochiPrep/commit/${sha}`
    : null;
}
