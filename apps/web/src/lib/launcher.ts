export type UpdateChannel = 'stable' | 'dev';

interface Build {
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
  updateChannel: UpdateChannel;
  devAvailable: boolean;
}

type LauncherCommand = 'interface_status' | 'interface_quit'
  | 'interface_get_settings' | 'interface_save_settings'
  | 'interface_check_update' | 'interface_install_update'
  | 'interface_restart' | 'interface_disarm';

export function launcherInvoke() {
  return (window as Window & {
    __TAURI__?: { core?: { invoke: <T>(command: LauncherCommand, args?: Record<string, unknown>) => Promise<T> } };
  }).__TAURI__?.core?.invoke;
}

export function buildLabel(build: Build) {
  return build.commit ? `${build.version} · ${build.commit.slice(0, 7)}` : build.version;
}
