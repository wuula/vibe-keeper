import { lazy, StrictMode, Suspense, useState } from "react";
import { createRoot } from "react-dom/client";
import "./styles/tokens.css";
import "./styles.css";
import "./features/workspace/workspace.css";
import { startAppearance } from "./theme/appearance";
import { startFocusModality } from "./theme/focusModality";
import { I18nProvider, clientLanguageTag, createI18n, ensureLocaleMessages, localeFromCode, resolveLocale, type Locale } from "./i18n";
import { AppErrorBoundary } from "./components/ErrorBoundary";


const App = lazy(() => import("./app/App").then((module) => ({ default: module.App })));
const MiniWindow = lazy(() => import("./features/mini/MiniWindow").then((module) => ({ default: module.MiniWindow })));
const params = new URLSearchParams(location.search);
const mini = params.get("view") === "mini";
const miniFallbackLocale = resolveLocale("auto", clientLanguageTag());
const miniI18n = createI18n(miniFallbackLocale);

/**
 * The compact window is part of the Desktop app, so it follows the same workspace language as the
 * main window instead of the host browser language. Desktop passes the resolved code in the URL for
 * the first paint; the mini snapshot keeps it in sync when the preference changes.
 */
const miniInitialLocale = localeFromCode(params.get("locale")) ?? miniFallbackLocale;

function MiniWindowHost() {
  const [locale, setLocale] = useState<Locale>(miniInitialLocale);
  return <I18nProvider locale={locale}><Suspense fallback={<p>{miniI18n.t("正在读取会话状态…")}</p>}><MiniWindow onLocale={setLocale} /></Suspense></I18nProvider>;
}

// ADR0385: RemoteEntry picks the direct or end-to-end encrypted relay transport first.
const RemoteApp = lazy(() => import("./features/remote/RemoteEntry").then((module) => ({ default: module.RemoteEntry })));
const remote = location.pathname === "/remote" || location.pathname === "/remote/";
const remoteLocale = resolveLocale("auto", clientLanguageTag());
const remoteI18n = createI18n(remoteLocale);

// ADR0497: one light appearance for the Desktop windows and remote pages alike.
startAppearance();
startFocusModality();
const root = document.getElementById("root");

if (!root) {
  throw new Error("Vibe Keeper root element is missing");
}

// ADR0519: an English first paint waits for its lazily loaded catalog; Chinese renders at once.
void ensureLocaleMessages(mini ? miniInitialLocale : remoteLocale).catch(() => undefined).then(() => createRoot(root).render(
  <StrictMode>
    <AppErrorBoundary>
      {mini
        ? <MiniWindowHost />
        : remote
          ? <I18nProvider locale={remoteLocale}><Suspense fallback={<p>{remoteI18n.t("正在连接工作空间…")}</p>}><RemoteApp /></Suspense></I18nProvider>
          : <Suspense fallback={<p>{remoteI18n.t("正在连接工作空间…")}</p>}><App /></Suspense>}
    </AppErrorBoundary>
  </StrictMode>,
));
