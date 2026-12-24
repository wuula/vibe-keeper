type State = "ground" | "escape" | "intermediate" | "csi" | "osc" | "string";
export type OutputFrameCheckpoint = { state: State; pending: string; stringEscape: boolean; dropping: boolean };
const LIMIT = 65536;

/** Keep xterm at a serializable parser boundary; unfinished controls travel with the cursor. */
export class TerminalOutputFrames {
  private state: State = "ground";
  private pending = "";
  private stringEscape = false;
  private dropping = false;
  truncated = false;
  constructor(saved?: OutputFrameCheckpoint) { if (saved) Object.assign(this, saved); }
  snapshot(): OutputFrameCheckpoint { return { state: this.state, pending: this.pending, stringEscape: this.stringEscape, dropping: this.dropping }; }
  reset() { this.state = "ground"; this.pending = ""; this.stringEscape = false; this.dropping = false; }

  feed(text: string): string {
    if (this.state === "ground" && !/[\x1b\x90\x98\x9b\x9d-\x9f]/.test(text)) return text;
    const output: string[] = [];
    const finish = () => { if (!this.dropping) output.push(this.pending); this.reset(); };
    for (const char of text) {
      const code = char.charCodeAt(0);
      if (this.state !== "ground" && (code === 0x18 || code === 0x1a)) { this.reset(); continue; }
      if (this.state === "osc" || this.state === "string") {
        const complete = code === 0x9c || (this.stringEscape && char === "\\") || (this.state === "osc" && code === 7);
        if (!this.dropping) this.pending += char;
        this.stringEscape = code === 0x1b;
        if (complete) finish();
      } else if (code === 0x1b || code === 0x9b || code === 0x9d || code === 0x90 || code === 0x98 || code === 0x9e || code === 0x9f) {
        this.reset();
        this.pending = char;
        this.state = code === 0x1b ? "escape" : code === 0x9b ? "csi" : code === 0x9d ? "osc" : "string";
      } else if (this.state === "ground") output.push(char);
      else {
        if (!this.dropping) this.pending += char;
        if (this.state === "escape" && char === "[") this.state = "csi";
        else if (this.state === "escape" && char === "]") this.state = "osc";
        else if (this.state === "escape" && "PX^_".includes(char)) this.state = "string";
        else if (this.state === "csi") { if (code >= 0x40 && code <= 0x7e) finish(); }
        else if (code >= 0x20 && code <= 0x2f) this.state = "intermediate";
        else if (code >= 0x30 && code <= 0x7e) finish();
      }
      if (this.pending.length > LIMIT) { this.pending = ""; this.dropping = true; this.truncated = true; }
    }
    return output.join("");
  }
}
