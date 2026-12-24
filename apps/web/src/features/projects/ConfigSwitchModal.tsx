import { useState, type RefObject } from "react";
import { Modal } from "../../components/ui";
import { translate as t } from "../../i18n";
import type { EmbeddedTerminal } from "../workspace/api";
import type { ContinuationOperation } from "./continuation";
import type { NewSessionPreset } from "./newSessionState";
import { OtherConfigWindowPanel } from "./OtherConfigWindowPanel";

// ADR0357: switching a configuration always opens a new window that may carry context.
export function ConfigSwitchModal({ source, continuationAvailable, onClose, onCreated, onEmbedded, onContinued, announce, returnFocus, identifySource }: {
  source: NewSessionPreset | null; continuationAvailable: boolean; identifySource?: () => Promise<unknown>;
  onContinued?: (result: ContinuationOperation, source: NewSessionPreset) => void;
  onClose: () => void; onCreated: () => void | Promise<unknown>; onEmbedded: (terminal: EmbeddedTerminal) => void;
  announce: (message: string) => void; returnFocus: RefObject<HTMLElement | null>;
}) {
  const [, setBusy] = useState(false);
  return <Modal title={source?.externalSession ? t("切换到内置终端") : t("切换配置")} className="other-config-modal config-switch-modal" onClose={onClose} returnFocus={returnFocus}>
    {source ? <OtherConfigWindowPanel source={source} continuationAvailable={continuationAvailable} onClose={onClose} onCreated={onCreated} onEmbedded={onEmbedded} onContinued={onContinued} announce={announce} onBusyChange={setBusy} identifySource={identifySource} /> : null}
  </Modal>;
}
