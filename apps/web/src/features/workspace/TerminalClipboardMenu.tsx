import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { translate } from "../../i18n";
import type { ClipboardMenu } from "./terminalClipboard";

export function TerminalClipboardMenu({ anchor, canPaste, onAction, onClose }: {
  anchor: ClipboardMenu;
  canPaste: boolean;
  onAction: (action: "copy" | "paste" | "all" | "sendToAi") => void;
  onClose: (restoreFocus?: boolean) => void;
}) {
  const menu = useRef<HTMLDivElement>(null);
  const close = useRef(onClose); close.current = onClose;
  const [position, setPosition] = useState({ left: anchor.left, top: anchor.top });
  useLayoutEffect(() => {
    const rect = menu.current!.getBoundingClientRect();
    setPosition({ left: Math.max(8, Math.min(anchor.left, window.innerWidth - rect.width - 8)), top: Math.max(8, Math.min(anchor.top, window.innerHeight - rect.height - 8)) });
    menu.current!.querySelector<HTMLButtonElement>("button:not(:disabled)")?.focus({ preventScroll: true });
  }, [anchor]);
  useEffect(() => {
    const outside = (event: Event) => { if (event.target instanceof Node && !menu.current?.contains(event.target)) close.current(false); };
    const dismiss = () => close.current(false);
    document.addEventListener("pointerdown", outside, true);
    document.addEventListener("focusin", outside);
    document.addEventListener("scroll", outside, true);
    window.addEventListener("resize", dismiss);
    window.addEventListener("blur", dismiss);
    return () => {
      document.removeEventListener("pointerdown", outside, true);
      document.removeEventListener("focusin", outside);
      document.removeEventListener("scroll", outside, true);
      window.removeEventListener("resize", dismiss);
      window.removeEventListener("blur", dismiss);
    };
  }, [anchor]);
  return createPortal(<div ref={menu} className="terminal-clipboard-menu" style={position} role="menu" aria-label={translate("终端复制粘贴")} onContextMenu={event => { event.preventDefault(); event.stopPropagation(); }} onKeyDown={event => {
    event.stopPropagation();
    if (event.key === "Escape" || event.key === "Tab") { event.preventDefault(); onClose(); }
    if (["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) {
      event.preventDefault();
      const buttons = [...menu.current!.querySelectorAll<HTMLButtonElement>("button:not(:disabled)")];
      const index = buttons.indexOf(document.activeElement as HTMLButtonElement);
      buttons[event.key === "Home" ? 0 : event.key === "End" ? buttons.length - 1 : (index + (event.key === "ArrowDown" ? 1 : -1) + buttons.length) % buttons.length]?.focus();
    }
  }}>
    <button type="button" role="menuitem" disabled={!anchor.selected} onClick={event => { if (event.isTrusted) onAction("copy"); }}>{translate("复制选中文本")}</button>
    <button type="button" role="menuitem" disabled={!anchor.selected} onClick={event => { if (event.isTrusted) onAction("sendToAi"); }}>{translate("发送选中内容给 AI")}</button>
    <button type="button" role="menuitem" disabled={!canPaste} onClick={event => { if (event.isTrusted) onAction("paste"); }}>{translate("粘贴剪贴板文本")}</button>
    <button type="button" role="menuitem" onClick={event => { if (event.isTrusted) onAction("all"); }}>{translate("全选终端输出")}</button>
  </div>, document.body);
}
