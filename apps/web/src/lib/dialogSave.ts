/**
 * The mount effect behind a dialog's "still open" flag: set on mount, cleared on unmount. Setting
 * it in the setup, not only at creation, matters under Strict Mode, which runs cleanup and setup
 * once more on mount and would otherwise leave a mounted dialog marked closed.
 */
export function trackOpen(open: { current: boolean }): () => void {
  open.current = true;
  return () => {
    open.current = false;
  };
}

/**
 * One Save of a dialog. `run` gives what was saved, or undefined after a refusal, which
 * `attempt` has already toasted with the server's text: the dialog then stays open to fix it. A
 * save that finishes after the dialog closed touches nothing, so it cannot close the next one.
 */
export async function finishSave(open: { current: boolean }, run: () => Promise<unknown>, setBusy: (busy: boolean) => void, close: () => void) {
  setBusy(true);
  const saved = await run();
  if (!open.current) return;
  setBusy(false);
  if (saved) close();
}
