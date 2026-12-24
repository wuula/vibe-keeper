import { validImageRef } from "./remoteImages";
import { finishSend, type ComposerState, type RemoteSend } from "./remoteConversationState";

const PREFIX = "vibe-remote-recovery-v1:";
const MAX_SESSIONS = 24;
const MAX_SENDS = 24;
const MAX_AGE = 7 * 24 * 60 * 60 * 1000;
type Saved = { at: number; state: ComposerState };
type Document = { version: 1; active?: string; sessions: Record<string, Saved> };
const empty = (): Document => ({ version: 1, sessions: {} });
const text = (value: unknown, max: number): value is string => typeof value === "string" && new TextEncoder().encode(value).length <= max;

/** Only outgoing drafts/receipts are saved. A recovered attempt can only be queried. */
export class RemoteRecoveryStore {
  private key: string;
  constructor(scope: string, private storage: Pick<Storage, "getItem" | "setItem" | "removeItem"> = localStorage) {
    this.key = PREFIX + scope;
  }
  private read(): Document {
    const raw = this.storage.getItem(this.key);
    if (!raw || raw.length > 1024 * 1024) return empty();
    let data: Document;
    try { data = JSON.parse(raw) as Document; } catch { return empty(); }
    if (data?.version !== 1 || !data.sessions || typeof data.sessions !== "object" || Array.isArray(data.sessions)) return empty();
    const sessions: Record<string, Saved> = {};
    for (const [id, row] of Object.entries(data.sessions).slice(-MAX_SESSIONS)) {
      if (!/^(codex|claude):[a-zA-Z0-9_-]+:[a-zA-Z0-9-]+$/.test(id) || !row || !Number.isFinite(row.at) || Date.now() - row.at > MAX_AGE || row.at > Date.now() + 60_000) continue;
      const value = row.state;
      if (!value || !text(value.draft, 32768) || !Array.isArray(value.sends) || value.sends.length > MAX_SENDS) continue;
      if (!value.sends.every((send) => send && text(send.id, 128) && /^[a-zA-Z0-9-]+$/.test(send.id) && text(send.text, 8192) && ["sending", "failed", "confirmed"].includes(send.phase) && Array.isArray(send.boundary) && send.boundary.length <= 512 && send.boundary.every((id) => text(id, 256)))) continue;
      if (value.images && (!Array.isArray(value.images) || value.images.length>4 || !value.images.every(validImageRef))) continue;
      if (!value.sends.every(send => !send.images || (Array.isArray(send.images) && send.images.length<=4 && send.images.every(validImageRef)))) continue;
      sessions[id] = { at: row.at, state: { images:value.images, draft: value.draft, draftRevision: Number.isSafeInteger(value.draftRevision) ? value.draftRevision : 0,
        sends: value.sends.map((send): RemoteSend => ({ id: send.id, images:send.images, text: send.text, phase: send.phase, boundary: send.boundary,
          matchedId: text(send.matchedId, 256) ? send.matchedId : undefined, answered: send.answered === true,
          restoredRevision: Number.isSafeInteger(send.restoredRevision) ? send.restoredRevision : undefined,
          resultState: ["pending", "succeeded", "failed", "outcome_unknown", "not_found"].includes(send.resultState ?? "") ? send.resultState : undefined })) } };
    }
    return { version: 1, sessions, active: typeof data.active === "string" && data.active in sessions ? data.active : undefined };
  }
  load(id: string): ComposerState | undefined {
    const state = this.read().sessions[id]?.state;
    if (!state) return;
    return state.sends.filter(send => send.phase === "sending").reduce((current, send) => finishSend(current, send.id, false), state);
  }
  active(): string | undefined { return this.read().active; }
  select(id: string | null): void {
    const data = this.read();
    data.active = id ?? undefined;
    this.storage.setItem(this.key, JSON.stringify(data));
  }
  save(id: string, state: ComposerState, active = false): void {
    const data = this.read();
    data.sessions[id] = { at: Date.now(), state: { images:state.images, draft: state.draft, draftRevision: state.draftRevision, sends: state.sends.slice(-MAX_SENDS) } };
    const newest = Object.entries(data.sessions).sort((a, b) => b[1].at - a[1].at).slice(0, MAX_SESSIONS);
    data.sessions = Object.fromEntries(newest);
    if (active) data.active = id;
    let encoded = JSON.stringify(data);
    while (encoded.length > 1024 * 1024 && Object.keys(data.sessions).length > 1) {
      const oldest = Object.keys(data.sessions).reverse().find(key => key !== id)!;
      delete data.sessions[oldest];
      encoded = JSON.stringify(data);
    }
    if (encoded.length > 1024 * 1024) throw new Error("Recovery storage limit");
    this.storage.setItem(this.key, encoded);
  }
  clear(): void { this.storage.removeItem(this.key); }
}

export function validRecoveryScope(value: string | null): string | null {
  return value && /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(value) ? value : null;
}
