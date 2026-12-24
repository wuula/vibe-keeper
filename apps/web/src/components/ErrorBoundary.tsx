import { Component, type ErrorInfo, type ReactNode } from "react";
import { translate as t } from "../i18n";

const MAX_SUMMARY_CHARS = 240;
const MAX_STACK_LINES = 5;
const MAX_STACK_LINE_CHARS = 160;

/**
 * Strips query/hash secrets and bounds error details so a crash screen is safe to screenshot
 * or paste into an issue without leaking tokens or long content (ADR0558).
 */
export function formatErrorReport(error: unknown, componentStack?: string | null): string {
  const err = error instanceof Error ? error : null;
  const name = (err?.name || "Error").replace(/\s+/g, " ").trim().slice(0, 48);
  const rawMessage = err ? err.message : typeof error === "string" ? error : "Unknown error";
  const message = sanitizeLine(rawMessage, MAX_SUMMARY_CHARS) || "Unknown error";
  const lines = [`${name}: ${message}`];
  const stackSource = err?.stack || componentStack || "";
  if (stackSource) {
    const frames = stackSource
      .split(/\r?\n/)
      .map(line => line.trim())
      .filter(line => line.length > 0 && line !== `${name}: ${message}`)
      .slice(0, MAX_STACK_LINES)
      .map(line => sanitizeLine(line, MAX_STACK_LINE_CHARS));
    if (frames.length) lines.push(...frames);
  }
  return lines.join("\n");
}

function sanitizeLine(value: string, maxChars: number): string {
  const redacted = value
    .replace(/\r?\n/g, " ")
    // Strip URL query strings and fragments (e.g. relay #vk1... secrets) while keeping file/line info.
    .replace(/([a-zA-Z][a-zA-Z0-9+.-]*:\/\/[^/\s]+[^\s?#]*)[?#][^\s)]+/g, "$1")
    .trim();
  return redacted.length > maxChars ? `${redacted.slice(0, maxChars - 3)}...` : redacted;
}

interface State {
  report: string | null;
  copied: boolean;
}

export class AppErrorBoundary extends Component<{ children: ReactNode; onReload?: () => void }, State> {
  state: State = { report: null, copied: false };

  static getDerivedStateFromError(error: unknown): State {
    return { report: formatErrorReport(error), copied: false };
  }

  componentDidCatch(error: unknown, info: ErrorInfo): void {
    const report = formatErrorReport(error, info.componentStack);
    if (report !== this.state.report) this.setState({ report });
  }

  private copyReport = (): void => {
    const report = this.state.report;
    if (!report) return;
    if (navigator.clipboard?.writeText) {
      void navigator.clipboard.writeText(report).then(() => this.setState({ copied: true }), () => undefined);
    }
  };

  private reload = (): void => {
    if (this.props.onReload) this.props.onReload();
    else window.location.reload();
  };

  render(): ReactNode {
    if (!this.state.report) return this.props.children;
    return <main className="app-crash-fallback" role="alert">
      <section className="app-crash-card">
        <h1>{t("界面发生未预期错误")}</h1>
        <p className="field-hint">{t("你可以复制下方错误信息反馈问题，或重新加载界面。")}</p>
        <pre className="app-crash-detail">{this.state.report}</pre>
        <div className="app-crash-actions">
          <button type="button" className="button subtle" onClick={this.copyReport}>
            {this.state.copied ? t("已复制错误信息") : t("复制错误信息")}
          </button>
          <button type="button" className="button" onClick={this.reload}>{t("重新加载")}</button>
        </div>
      </section>
    </main>;
  }
}
