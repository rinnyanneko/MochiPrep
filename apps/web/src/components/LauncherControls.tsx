import { useEffect, useState } from 'react';
import { Download, Power, X } from 'lucide-react';
import { api } from '@/lib/api';
import { commitUrl, launcherInvoke, type Build, type LauncherSettings, type LauncherStatus } from '@/lib/launcher';
import { exchangeNames } from '@/lib/venue';
import { useApp } from '@/store';
import { Button, Card, CardHeader, Dialog, Field, Input, Select } from './ui';
import { t } from '@/lib/i18n';

const RELEASES_PAGE = 'https://github.com/rinnyanneko/MochiPrep/releases/latest';
const DISMISSED_UPDATE = 'mochi.dismissedUpdate';

function BuildLabel({ build }: Readonly<{ build: Build }>) {
  const url = commitUrl(build.commit);
  return (
    <span>
      {build.version}
      {url && build.commit && <> · <a className="underline underline-offset-2" href={url} target="_blank" rel="noreferrer">{build.commit.slice(0, 7)}</a></>}
    </span>
  );
}

function dismissedUpdate() {
  try { return localStorage.getItem(DISMISSED_UPDATE); } catch { return null; }
}

function useLauncherStatus() {
  const [status, setStatus] = useState<LauncherStatus | null>(null);
  useEffect(() => {
    const invoke = launcherInvoke();
    if (!invoke) return;
    let active = true;
    const check = async () => {
      const current = await invoke<LauncherStatus>('interface_status').catch(() => null);
      if (active) setStatus(current);
    };
    void check();
    const timer = window.setInterval(check, 2_000);
    return () => {
      active = false;
      window.clearInterval(timer);
    };
  }, []);
  return status;
}

function launcherError(error: unknown) {
  useApp.getState().toast('error', error instanceof Error ? error.message : String(error));
}

function InstallUpdate({ status }: Readonly<{ status: LauncherStatus }>) {
  const [busy, setBusy] = useState(false);
  if (status.phase !== 'ready' || !status.candidate) return null;
  if (status.packageManaged) {
    return <a className="font-semibold underline" href={RELEASES_PAGE} target="_blank" rel="noreferrer">{t('View release')}</a>;
  }
  const id = status.candidate.id;
  const install = async () => {
    setBusy(true);
    try {
      await launcherInvoke()?.('interface_install_update', { candidate: id });
    } catch (error) {
      launcherError(error);
    } finally {
      setBusy(false);
    }
  };
  return <Button size="sm" disabled={busy} onClick={() => void install()}>{t('Install and restart')}</Button>;
}

export function UpdateBanner() {
  const status = useLauncherStatus();
  const [dismissed, setDismissed] = useState(dismissedUpdate);
  const candidate = status?.candidate;
  if (!status || !candidate || candidate.id === dismissed || (status.phase !== 'ready' && status.phase !== 'downloading')) return null;
  const dismiss = () => {
    setDismissed(candidate.id);
    try { localStorage.setItem(DISMISSED_UPDATE, candidate.id); } catch { /* Keep the in-memory dismissal. */ }
  };
  return (
    <div className="flex items-center gap-2 bg-info-soft px-4 py-2 text-xs text-info">
      <Download className="size-4 shrink-0" aria-hidden="true" />
      <span role="status">{status.phase === 'downloading' ? t('Downloading') : t('Available')} <BuildLabel build={candidate} /></span>
      <InstallUpdate status={status} />
      <Button className="ml-auto" size="icon" variant="ghost" aria-label={t('Dismiss update')} onClick={dismiss}><X /></Button>
    </div>
  );
}

function updateText(status: LauncherStatus) {
  switch (status.phase) {
    case 'checking': return t('Checking for updates…');
    case 'downloading': return status.progress === null ? t('Downloading update…') : t('Downloading update… {progress}%', { progress: status.progress });
    case 'ready': return status.packageManaged ? t('Update available through your package manager') : t('Ready to install');
    case 'installing': return t('Installing update…');
    case 'waitingForStable': return t('Waiting for the next Stable release');
    case 'error': return status.error ?? t('Update failed');
    case 'idle': return null;
  }
}

export function DesktopSettings() {
  const status = useLauncherStatus();
  const [settings, setSettings] = useState<LauncherSettings | null>(null);
  const [saved, setSaved] = useState<LauncherSettings | null>(null);
  const [port, setPort] = useState('');
  const [pending, setPending] = useState(false);
  const [disarming, setDisarming] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const invoke = launcherInvoke();
  useEffect(() => {
    if (!invoke) return;
    let active = true;
    void invoke<LauncherSettings>('interface_get_settings').then((value) => {
      if (!active) return;
      setSettings(value);
      setSaved(value);
      setPort(String(value.port));
    }).catch((error: unknown) => { if (active) setLoadError(String(error)); });
    return () => { active = false; };
  }, [invoke]);
  if (!invoke) return null;
  const run = async (action: () => Promise<unknown>) => {
    setPending(true);
    try {
      await action();
    } catch (error) {
      launcherError(error);
    } finally {
      setPending(false);
    }
  };
  const disabled = pending || status?.phase === 'installing';
  const message = status && (status.error ?? updateText(status));
  const disarm = async () => {
    setDisarming(true);
    try {
      await invoke('interface_disarm');
    } catch (error) {
      launcherError(error);
    } finally {
      setDisarming(false);
    }
  };
  return (
    <Card>
      <CardHeader title={t('Desktop')} />
      <div className="space-y-4 px-5 pb-5">
        {loadError && <p role="alert" className="text-sm text-ink-2">{loadError}</p>}
        {status && <div className="space-y-1 text-sm">
          <p>{status.installedChannel === 'dev' ? t('Installed Dev') : t('Installed Stable')} <span className="font-mono"><BuildLabel build={status} /></span></p>
          {status.candidate && <p>{t('Update')} <span className="font-mono"><BuildLabel build={status.candidate} /></span></p>}
          {message && <p role="status" className="text-ink-2">{message}</p>}
          <InstallUpdate status={status} />
        </div>}
        {settings && saved && <form className="space-y-3" onSubmit={(event) => {
          event.preventDefault();
          void run(async () => {
            const result = await invoke<LauncherSettings>('interface_save_settings', {
              changes: {
                ...(port !== String(saved.port) ? { port } : {}),
                ...(settings.autostart !== saved.autostart ? { autostart: settings.autostart } : {}),
                ...(settings.checkUpdates !== saved.checkUpdates ? { checkUpdates: settings.checkUpdates } : {}),
                ...(settings.desktopNotifications !== saved.desktopNotifications ? { desktopNotifications: settings.desktopNotifications } : {}),
                ...(settings.updateChannel !== saved.updateChannel ? { updateChannel: settings.updateChannel } : {}),
              },
            });
            setSaved(result);
            setSettings(result);
            setPort(String(result.port));
            useApp.getState().toast('info', t('Desktop settings saved'));
          });
        }}>
          <div className="grid gap-3 sm:grid-cols-2">
            <Field label={t('Update channel')}>
              <Select value={settings.updateChannel} disabled={disabled} onChange={(event) => {
                const updateChannel = event.target.value === 'dev' ? 'dev' : 'stable';
                setSettings({ ...settings, updateChannel });
              }}>
                <option value="stable">{t('Stable')}</option>
                <option value="dev" disabled={!settings.devAvailable}>{t('Dev')}</option>
              </Select>
            </Field>
            <Field label={t('Backend port')}><Input value={port} inputMode="numeric" required disabled={disabled} onChange={(event) => setPort(event.target.value)} /></Field>
          </div>
          {settings.installedChannel === 'dev' && settings.updateChannel === 'stable' && (
            <p className="text-xs text-warn" data-testid="stable-plugins-warning">{t('Stable does not accept exchange plugins from Dev. After the Stable version installs, exchange accounts stay disconnected, and their positions cannot be closed through MochiPrep, until you install the Stable plugins in Settings > Exchanges.')} {t('The Discord plugin from Dev stops too, and sends no notifications until you install the Stable one in Settings > Integrations.')}</p>
          )}
          {!settings.devAvailable && <p className="text-xs text-ink-2">{t('Dev updates are unavailable for this installation.')}</p>}
          <label className="flex items-center gap-2 text-sm">
            <input type="checkbox" checked={settings.autostart} disabled={disabled} onChange={(event) => setSettings({ ...settings, autostart: event.target.checked })} />
            {t('Start MochiPrep when I log in')}
          </label>
          <label className="flex items-center gap-2 text-sm">
            <input type="checkbox" checked={settings.checkUpdates} disabled={disabled} onChange={(event) => setSettings({ ...settings, checkUpdates: event.target.checked })} />
            {t('Check and download updates automatically')}
          </label>
          <div>
            <label className="flex items-center gap-2 text-sm">
              <input type="checkbox" checked={settings.desktopNotifications} disabled={disabled} onChange={(event) => setSettings({ ...settings, desktopNotifications: event.target.checked })} />
              {t('Show desktop notifications')}
            </label>
            <p className="mt-1 text-xs text-ink-2">{t('Shown by this computer even with this window closed, while MochiPrep runs in the tray. The Notifications settings choose which events.')}</p>
          </div>
          <Button type="submit" size="sm" variant="primary" disabled={disabled}>{t('Save desktop settings')}</Button>
        </form>}
        <div className="flex flex-wrap gap-2">
          <Button size="sm" disabled={disabled || status?.phase === 'checking' || status?.phase === 'downloading'} onClick={() => void run(() => invoke('interface_check_update'))}>{t('Check for updates')}</Button>
          <Button size="sm" disabled={disabled} onClick={() => void run(() => invoke('interface_test_notification'))}>{t('Test desktop notification')}</Button>
          <Button size="sm" disabled={disabled} onClick={() => void run(() => invoke('interface_restart'))}>{t('Restart backend')}</Button>
          <Button size="sm" disabled={disarming} onClick={() => void disarm()}>{t('Disarm all real accounts')}</Button>
        </div>
      </div>
    </Card>
  );
}
export function ShutdownButton({ onStopped }: Readonly<{ onStopped: () => void }>) {
  const connected = useApp((s) => s.connected);
  const exchangeVenues = useApp((s) => s.exchange);
  const names = exchangeNames(exchangeVenues.map((e) => e.venue));
  const [confirm, setConfirm] = useState(false);
  const [stopping, setStopping] = useState(false);
  const invoke = launcherInvoke();
  const label = invoke ? t('Quit MochiPrep') : t('Stop backend');

  const stop = async () => {
    setStopping(true);
    try {
      if (invoke) {
        await invoke('interface_quit');
      } else {
        await api.post('/shutdown');
        onStopped();
      }
      setConfirm(false);
    } catch (error) {
      useApp.getState().toast('error', error instanceof Error ? error.message : String(error));
    } finally {
      setStopping(false);
    }
  };

  return (
    <>
      <Button size="sm" variant="ghost" aria-label={label} title={label} disabled={stopping || (!invoke && !connected)} onClick={() => {
        if (invoke) void stop();
        else setConfirm(true);
      }}>
        <Power /> <span className="max-sm:hidden">{label}</span>
      </Button>
      <Dialog title={t('Stop the backend?')} open={confirm} onOpenChange={setConfirm}>
        <p className="text-sm text-ink-2">
          {t('This stops local agents and disconnects all MochiPrep tabs. Positions and orders on {names} remain active.', { names })}
        </p>
        <div className="mt-4 flex justify-end gap-2">
          <Button variant="ghost" disabled={stopping} onClick={() => setConfirm(false)}>{t('Cancel')}</Button>
          <Button variant="danger" disabled={stopping} onClick={() => void stop()}>{label}</Button>
        </div>
      </Dialog>
    </>
  );
}
