import { ClipboardCopy, Download } from 'lucide-react';
import { Button, Dialog, Textarea } from '@/components/ui';
import { attempt, useApp } from '@/store';
import { t } from '@/lib/i18n';

/** Shows an export to download or copy: file downloads do not work in every desktop webview. */
export function ExportDialog({
  title,
  description,
  label,
  text,
  filename,
  mime,
  copied,
  onClose,
}: Readonly<{ title: string; description: string; label: string; text: string; filename: string; mime: string; copied: string; onClose(): void }>) {
  const download = () => {
    const url = URL.createObjectURL(new Blob([text], { type: mime }));
    const link = document.createElement('a');
    link.href = url;
    link.download = filename;
    link.click();
    // WebKit webviews can cancel a download whose URL is revoked in the same task as the click.
    setTimeout(() => URL.revokeObjectURL(url), 0);
  };
  const copy = () =>
    attempt(async () => {
      await navigator.clipboard.writeText(text);
      useApp.getState().toast('info', copied);
    });
  const extension = filename.slice(filename.lastIndexOf('.'));
  return (
    <Dialog open onOpenChange={onClose} title={title} description={description} wide>
      <Textarea readOnly aria-label={label} value={text} className="h-64 font-mono text-[11px]" />
      <div className="mt-4 flex flex-wrap justify-end gap-2">
        <Button onClick={onClose}>{t('Back')}</Button>
        <Button onClick={copy}><ClipboardCopy /> {t('Copy')}</Button>
        <Button variant="primary" onClick={download}><Download /> {t('Download {extension}', { extension })}</Button>
      </div>
    </Dialog>
  );
}
