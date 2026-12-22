import { t } from './i18n';

/** Sizes and durations in the unit worth reading, for estimates shown before a download. */
export function formatBytes(bytes: number): string {
  if (bytes < 1024 * 1024) return `${Math.max(1, Math.round(bytes / 1024))} KB`;
  if (bytes < 1024 ** 3) return `${(bytes / 1024 ** 2).toFixed(bytes < 10 * 1024 ** 2 ? 1 : 0)} MB`;
  return `${(bytes / 1024 ** 3).toFixed(1)} GB`;
}

export function formatDuration(seconds: number): string {
  if (seconds < 60) return t('under a minute');
  const minutes = Math.round(seconds / 60);
  if (minutes < 60) return t('about {minutes} min', { minutes });
  const hours = Math.floor(minutes / 60);
  return t('about {hours} h {minutes} min', { hours, minutes: minutes % 60 });
}
