export const MAX_SELECTION_CSI = 4096;
const MOUSE_TRACKING = new Set([9, 1000, 1002, 1003]);
type ParseState = "ground" | "escape" | "intermediate" | "csi" | "passthrough" | "discard";
export type TerminalMouseMode = { tracking: number; encoding: "default" | "sgr" | "pixels" };

export class TerminalSelectionOutput {
  private state: ParseState = "ground";
  private pending = "";
  mouse: TerminalMouseMode = { tracking: 0, encoding: "default" };
  mouseRevision = 0;

  private clearSequence() { this.state = "ground"; this.pending = ""; }

  reset() { this.clearSequence(); this.mouse = { tracking: 0, encoding: "default" }; this.mouseRevision++; }

  private modeParameters(final: string): string {
    if ((final !== "h" && final !== "l") || !/^\?[\d;:]*$/.test(this.pending)) return this.pending;
    return "?" + this.pending.slice(1).split(";").map((parameter, index) => {
      const parts = parameter.split(":");
      const mode = Number(parts[0]);
      if (index < 32) {
        if (MOUSE_TRACKING.has(mode)) {
          const tracking = final === "h" ? mode : 0;
          if (this.mouse.tracking !== tracking) this.mouseRevision++;
          this.mouse.tracking = tracking;
        }
        if (mode === 1006 || mode === 1016) {
          const encoding = final === "l" ? "default" : mode === 1006 ? "sgr" : "pixels";
          if (this.mouse.encoding !== encoding) this.mouseRevision++;
          this.mouse.encoding = encoding;
        }
      }
      if (final === "h" && MOUSE_TRACKING.has(mode)) parts[0] = "0";
      return parts.join(":");
    }).join(";");
  }

  feed(text: string): string {
    let output = "";
    for (const character of text) {
      const code = character.charCodeAt(0);
      if (code === 0x1b || code === 0x9b) {
        this.state = code === 0x1b ? "escape" : "csi";
        this.pending = "";
        output += character;
      } else if (code === 0x18 || code === 0x1a || (code >= 0x80 && code <= 0x9f)) {
        this.clearSequence(); output += character;
      } else if (this.state === "csi" || this.state === "passthrough" || this.state === "discard") {
        if (code < 0x20 || code === 0x7f) output += character;
        else if (code >= 0x40 && code <= 0x7e) {
          if (this.state === "csi") output += this.modeParameters(character) + character;
          else if (this.state === "passthrough") output += character;
          this.clearSequence();
        } else if (this.state === "passthrough") output += character;
        else if (this.state === "csi") {
          if (code < 0x40) {
            const collecting = this.pending.length === 0 ? character === "?" : code >= 0x30 && code <= 0x3b;
            if (!collecting) { output += this.pending + character; this.pending = ""; this.state = "passthrough"; }
            else if (this.pending.length < MAX_SELECTION_CSI) this.pending += character;
            else { output += "\x18"; this.pending = ""; this.state = "discard"; }
          } else { output += this.pending + character; this.clearSequence(); }
        }
      } else {
        if (this.state === "escape" || this.state === "intermediate") {
          if (this.state === "escape" && character === "c") { this.mouse = { tracking: 0, encoding: "default" }; this.mouseRevision++; }
          if (this.state === "escape" && character === "[") this.state = "csi";
          else if (code >= 0x20 && code <= 0x2f) this.state = "intermediate";
          else if (code >= 0x20 && code !== 0x7f) this.state = "ground";
        }
        output += character;
      }
    }
    return output;
  }
}
