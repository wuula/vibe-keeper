/**
 * ADR0453: in-page notification that files below a workspace root may have changed (a save,
 * create/rename/delete, a visible file changed on disk, an AI turn ended). Listeners such as the
 * Git view use it to refresh promptly instead of polling `git status`.
 */
type Listener = () => void;
const listeners = new Set<Listener>();

export function notifyWorkspaceChanged() {
  for (const listener of [...listeners]) listener();
}

export function onWorkspaceChanged(listener: Listener): () => void {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}
