import type { ReactNode } from "react";

/** ADR0476: a left-pane view's own row under the titlebar's view tabs: its name on the left
 *  (the tabs are icon-only) and its actions on the right. */
export function ViewHeader({ title, children }: { title: ReactNode; children: ReactNode }) {
  return <div className="workbench-side-header">
    <h2>{title}</h2>
    <div className="workspace-roots-actions">{children}</div>
  </div>;
}
