import { translate as t } from "../../i18n";
import { shortcutLabel, shortcutPlatform, useShortcutOverrides } from "../shortcuts/shortcuts";
import { toggleEditorWrap } from "./editorPreferences";
import { ToolbarIcon } from "./ToolbarMenu";

/** ADR0445/ADR0459/ADR0463: word wrap for every editor (an icon toggle), also bound via `toggleWordWrap`. */
export function WrapToggle({ wrap }: { wrap: boolean }) {
  useShortcutOverrides();
  return <ToolbarIcon icon="wrap" className="file-viewer-wrap" label={t("自动换行")} shortcut={shortcutLabel("toggleWordWrap", shortcutPlatform())} pressed={wrap} onClick={toggleEditorWrap} />;
}
