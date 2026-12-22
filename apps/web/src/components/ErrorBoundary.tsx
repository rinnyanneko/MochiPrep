import { Component, type ReactNode } from 'react';
import { RotateCcw } from 'lucide-react';
import { Button, EmptyState } from './ui';
import { t } from '@/lib/i18n';

function PageError({ error }: Readonly<{ error: Error }>) {
  return (
    <div role="alert" data-testid="page-error">
      <EmptyState
        title={t('This page stopped because of an error')}
        detail={<>{t('Agents and orders run in the backend and are not affected. Reload to open the page again.')} <span className="mt-2 block font-mono break-words">{error.message}</span></>}
        action={<Button variant="primary" onClick={() => location.reload()}><RotateCcw /> {t('Reload the page')}</Button>}
      />
    </div>
  );
}

interface Props {
  children: ReactNode;
  /** What is shown inside. When it changes, an earlier error no longer applies. */
  view?: string;
}

/**
 * Shows an error in place of what threw it. Without one React removes the whole interface, which
 * leaves only the dark background. React itself writes the error to the browser's console.
 */
export class ErrorBoundary extends Component<Props, { error: Error | null }> {
  override state: { error: Error | null } = { error: null };

  static getDerivedStateFromError(error: unknown) {
    return { error: error instanceof Error ? error : new Error(String(error)) };
  }

  override componentDidUpdate(previous: Props) {
    if (this.state.error && previous.view !== this.props.view) this.setState({ error: null });
  }

  override render() {
    return this.state.error ? <PageError error={this.state.error} /> : this.props.children;
  }
}
