import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Icon, IconButton, StatusPill, ToolMark, type Announce } from "../../components/ui";
import { conversationStatus } from "../../lib/model";
import { translate as t } from "../../i18n";
import { SessionModelConfig } from "../model-configs/SessionModelConfig";
import { OpenDirectoryTerminal } from "../sessions/OpenDirectoryTerminal";
import { remoteErrorMessage, remoteOperationId, remoteRequest, type RemoteSession } from "./remote";
import { RemoteSwitchToBuiltIn, switchOffered } from "./RemoteSwitchToBuiltIn";
import { remoteSessionTitle } from "./RemoteSessionList";

export function RemoteSessionSheet({
  session,
  discoveryFailed,
  onClose,
  onUpdated,
  onNewSameDirectory,
  onOpenPast,
  announce,
}: {
  session: RemoteSession;
  discoveryFailed: boolean;
  onClose: () => void;
  onUpdated: () => void | Promise<unknown>;
  onNewSameDirectory: (session: RemoteSession) => void;
  onOpenPast?: (directory: string) => void;
  announce: Announce;
}) {
  const [guardBusy, setGuardBusy] = useState(false);
  const [closeBusy, setCloseBusy] = useState(false);
  const [confirmingClose, setConfirmingClose] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const sheetRef = useRef<HTMLDivElement>(null);
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    setConfirmingClose(false);
    setError(null);
    return () => { mounted.current = false; };
  }, [session.session_id]);
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !guardBusy && !closeBusy) {
        event.stopPropagation();
        onClose();
      }
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [guardBusy, closeBusy, onClose]);

  const busy = guardBusy || closeBusy;
  const stale = !!session.stale || discoveryFailed;
  const guardEnabled = !!session.guard_enabled;
  const guardDisabled = stale || busy || (!guardEnabled && !session.actions.guard);
  const closeDisabled = stale || busy || (!session.embedded_terminal && !!session.not_started && session.tool !== "codex");
  const title = remoteSessionTitle(session);
  const showSwitch = switchOffered(session);

  const toggleGuard = async () => {
    if (guardDisabled) return;
    const nextEnabled = !guardEnabled;
    setGuardBusy(true);
    setError(null);
    try {
      const result = await remoteRequest<{ enabled: boolean }>(
        `/v1/sessions/${encodeURIComponent(session.session_id)}/guard`,
        { operation_id: remoteOperationId(), enabled: nextEnabled },
      );
      if (!mounted.current) return;
      announce(result.enabled ? t("守护已开启。") : t("守护已关闭。"));
      void Promise.resolve(onUpdated()).catch(() => undefined);
      onClose();
    } catch (reason) {
      if (!mounted.current) return;
      setError(remoteErrorMessage(reason));
      announce(t("守护操作未确认，请核对状态后重试。"), "warning");
    } finally {
      if (mounted.current) setGuardBusy(false);
    }
  };

  const confirmCloseSession = async () => {
    if (closeDisabled) return;
    setCloseBusy(true);
    setError(null);
    try {
      const result = await remoteRequest<{ accepted: boolean }>(
        `/v1/sessions/${encodeURIComponent(session.session_id)}/close`,
        { operation_id: remoteOperationId() },
      );
      if (!result?.accepted) throw new Error("Unconfirmed close");
      if (!mounted.current) return;
      announce(session.embedded_terminal ? t("内置终端已结束。") : t("会话已关闭。"));
      void Promise.resolve(onUpdated()).catch(() => undefined);
      onClose();
    } catch (reason) {
      if (!mounted.current) return;
      setError(remoteErrorMessage(reason));
      announce(t("关闭操作未确认，请刷新列表核对状态。"), "warning");
    } finally {
      if (mounted.current) setCloseBusy(false);
    }
  };

  return createPortal(
    <div
      className="remote-sheet-backdrop"
      onClick={(event) => {
        if (event.target === event.currentTarget && !busy) onClose();
      }}
    >
      <div
        ref={sheetRef}
        className="remote-sheet"
        role="dialog"
        aria-modal="true"
        aria-label={t("会话操作：{name}", { name: title })}
      >
        <div className="remote-sheet-handle" aria-hidden="true" />
        <header className="remote-sheet-head">
          <div className="remote-sheet-title-row">
            <ToolMark tool={session.tool} />
            <strong>{title}</strong>
            <span className={`source-badge ${session.embedded_terminal ? "embedded" : "native"}`}>
              {session.embedded_terminal ? t("内置终端") : t("外部终端")}
            </span>
          </div>
          <IconButton icon="close" label={t("关闭")} disabled={busy} onClick={onClose} />
        </header>
        <div className="remote-sheet-meta">
          <StatusPill status={conversationStatus(session.status)} />
          <SessionModelConfig
            tool={session.tool}
            config={session.launch_config}
            sessionConfig={session.session_config}
            fileState={session.config_file_state}
            stale={stale}
          />
          {session.working_directory ? (
            <span className="remote-sheet-path" title={session.working_directory}>
              {session.working_directory}
            </span>
          ) : null}
        </div>
        {error ? <p className="remote-sheet-error" role="alert">{error}</p> : null}
        <div className="remote-sheet-actions">
          <button
            type="button"
            className={`remote-sheet-action${guardEnabled ? " is-active" : ""}`}
            aria-busy={guardBusy}
            aria-pressed={guardEnabled}
            disabled={guardDisabled}
            onClick={() => void toggleGuard()}
          >
            <Icon name="shield" />
            <span className="remote-sheet-action-label">
              {guardBusy
                ? (guardEnabled ? t("正在关闭…") : t("正在开启…"))
                : (guardEnabled ? t("关闭守护") : t("开启守护"))}
            </span>
            <span className="remote-sheet-action-state">{guardEnabled ? t("已开启") : t("未开启")}</span>
          </button>

          <button
            type="button"
            className="remote-sheet-action"
            disabled={stale || busy || !session.working_directory}
            onClick={() => {
              onClose();
              onNewSameDirectory(session);
            }}
          >
            <Icon name="plus" />
            <span className="remote-sheet-action-label">{t("新建同目录会话")}</span>
          </button>

          {onOpenPast && session.working_directory ? (
            <button
              type="button"
              className="remote-sheet-action"
              disabled={busy}
              onClick={() => {
                onClose();
                onOpenPast(session.working_directory);
              }}
            >
              <Icon name="history" />
              <span className="remote-sheet-action-label">{t("此项目的历史")}</span>
            </button>
          ) : null}

          {showSwitch ? (
            <RemoteSwitchToBuiltIn
              variant="sheet"
              session={session}
              latestMessageId={session.latest_message_id}
              onSwitched={() => {
                void Promise.resolve(onUpdated()).catch(() => undefined);
                onClose();
              }}
            />
          ) : null}

          {session.working_directory ? (
            <OpenDirectoryTerminal
              variant="sheet"
              sessionId={session.session_id}
              path={session.working_directory}
              disabled={stale || busy}
            />
          ) : null}

          <div className="remote-sheet-divider" aria-hidden="true" />

          {!confirmingClose ? (
            <button
              type="button"
              className="remote-sheet-action danger"
              disabled={closeDisabled}
              onClick={() => { setError(null); setConfirmingClose(true); }}
            >
              <Icon name="close" />
              <span className="remote-sheet-action-label">
                {session.embedded_terminal ? t("结束终端") : t("关闭会话")}
              </span>
            </button>
          ) : (
            <div className="remote-sheet-confirm" role="group" aria-label={session.embedded_terminal ? t("确认结束") : t("确认关闭")}>
              <p>
                {session.embedded_terminal
                  ? t("将结束电脑上这个内置终端及其运行中的进程，未保存的输入会丢失。")
                  : t("将关闭此外部会话，并同时关闭该会话的守护与定时任务。")}
              </p>
              <div className="remote-sheet-confirm-actions">
                <button
                  type="button"
                  className="button subtle"
                  disabled={closeBusy}
                  onClick={() => setConfirmingClose(false)}
                >
                  {t("取消")}
                </button>
                <button
                  type="button"
                  className="button danger"
                  aria-busy={closeBusy}
                  disabled={closeBusy}
                  onClick={() => void confirmCloseSession()}
                >
                  {closeBusy
                    ? t("正在处理…")
                    : (session.embedded_terminal ? t("确认结束") : t("确认关闭"))}
                </button>
              </div>
            </div>
          )}
        </div>
      </div>
    </div>,
    document.body,
  );
}
