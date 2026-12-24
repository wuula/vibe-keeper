/**
 * ADR0453: unsaved working-tree edits made in a diff tab survive switching tabs (only the active
 * tab of a group is mounted). Kept in a tiny module so the page can drop drafts on close without
 * loading the diff editor chunk.
 */
const drafts = new Map<string, { text: string; revision: string }>();
export const diffDraft = (key: string) => drafts.get(key);
export const keepDiffDraft = (key: string, text: string, revision: string) => { drafts.set(key, { text, revision }); };
export const dropDiffDraft = (key: string) => { drafts.delete(key); };
