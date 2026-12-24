export type HostForeground = "unknown" | "tool" | "shell";

/** How long an exit key or `/exit` line counts as the user's intent to leave the tool. */
export const TOOL_EXIT_INTENT_WINDOW_MS = 10_000;
/** A tool that exits quickly after releasing the terminal never shows the hint. */
export const TOOL_EXIT_HINT_DELAY_MS = 400;

const EXIT_KEYS = /[\x03\x04]/;
const EXIT_COMMAND = /(?:^|\s)\/(?:exit|quit)\s*$/;
const TYPED_TAIL = 32;

/**
 * Detects an AI tool that is shutting down after the user asked it to exit (ADR0383).
 *
 * The signal is purely local: recent exit input in this terminal, a Host foreground that is still
 * the tool, and the tool switching bracketed paste from on to off. It never acts on the process.
 */
export class ToolExitWatch {
  private intentAt = Number.NEGATIVE_INFINITY;
  private typed = "";
  private armed = false;
  private released = false;

  /** Records text sent to the terminal. */
  input(text: string, now: number) {
    if (EXIT_KEYS.test(text)) this.intentAt = now;
    for (const character of text) {
      if (character === "\r" || character === "\n") {
        if (EXIT_COMMAND.test(this.typed)) this.intentAt = now;
        this.typed = "";
      } else if (character === "\x7f" || character === "\b") {
        this.typed = this.typed.slice(0, -1);
      } else if (character >= " ") {
        this.typed = (this.typed + character).slice(-TYPED_TAIL);
      } else {
        this.typed = "";
      }
    }
  }

  /** Updates the state from the current terminal mode and Host foreground; returns whether the tool is exiting. */
  observe(foreground: HostForeground, bracketedPaste: boolean, now: number): boolean {
    if (foreground !== "tool") {
      this.armed = false;
      this.released = false;
      return false;
    }
    if (bracketedPaste) {
      this.armed = true;
      this.released = false;
      return false;
    }
    if (this.armed && now - this.intentAt <= TOOL_EXIT_INTENT_WINDOW_MS) this.released = true;
    this.armed = false;
    return this.released;
  }

  get exiting() {
    return this.released;
  }

  reset() {
    this.intentAt = Number.NEGATIVE_INFINITY;
    this.typed = "";
    this.armed = false;
    this.released = false;
  }
}
