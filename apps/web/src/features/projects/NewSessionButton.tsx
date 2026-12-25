import { ContinuationPanel, pendingContinuation } from "./ContinuationPanel";
import { listEmbedded } from "../workspace/api";
import { launchEmbedded, launchEmbeddedShell, queryEmbedded, type EmbeddedTerminal, type WorkspaceOperation } from "../workspace/api";
import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Icon, Modal, Notice, toolLabel, type Announce } from "../../components/ui";
import { isContinuationTool, LAUNCH_TOOLS, type ToolKind } from "../../lib/model";
import { remoteOperationId } from "../remote/remote";
import { launchMessage, launchSession, launchStatus, listProjects, projectError, type CreatedRemoteLaunch, type LaunchRequest, type LaunchStatus, type ProjectList } from "./projects";
import type { ModelConfigSummary } from "../model-configs/modelConfigs";
import { RemoteModelConfigEditor } from "../remote/RemoteModelConfigs";
import { translate as t } from "../../i18n";
import { mergeRecentDirectories, normalizeRecentDirectory, readRecentDirectories, rememberDirectory, removeRecentDirectory, type NewSessionPreset, type NewSessionRequest } from "./newSessionState";
import { ProjectDirectoryDropdown } from "./ProjectDirectoryDropdown";
import { SelectDropdown, type SelectGroup, type SelectOption } from "../../components/SelectDropdown";
import { SettingsHint } from "../../components/settings";
import { ToolInstallHelp, type InstallableTool } from "./ToolInstallHelp";
type LaunchProgram = "shell" | ToolKind;
import { readPending, savePending } from "./pendingLaunch";

const WORKSPACE_ROOT_PREFIX = "workspace:";
// ADR0555: cache the most recent remote directory list so reopening New Session is immediate while
// a background refresh updates availability without locking the form.
let cachedRemoteCatalog: ProjectList | null = null;

function remoteDirectoryChoices(list: ProjectList | null) {
  const workspaceRoots = list?.workspace_roots ?? [];
  const rootPaths = new Set(workspaceRoots.map(root => root.path));
  const recentProjects = (list?.projects ?? []).filter(row => !rootPaths.has(row.project.path));
  const all = [
    ...workspaceRoots.map(root => ({ value: `${WORKSPACE_ROOT_PREFIX}${root.root_id}`, name: root.name, path: root.path, available: root.available })),
    ...recentProjects.map(row => ({ value: row.project.project_id, name: row.project.name, path: row.project.path, available: row.available })),
  ];
  return { workspaceRoots, recentProjects, all };
}

export function NewSessionButton({ remote = false, disabled = false, compact = false, hideTrigger = false, openRequest, onCreated, onRemoteLaunched, announce, onEmbedded, continuationAvailable = false, continuationSources = [] }: { continuationSources?: NewSessionPreset[]; continuationAvailable?: boolean; remote?: boolean; disabled?: boolean; compact?: boolean; hideTrigger?: boolean; openRequest?: NewSessionRequest; onCreated: () => void | Promise<unknown>; onRemoteLaunched?: (launch: CreatedRemoteLaunch) => void; announce: Announce; onEmbedded?: (terminal: EmbeddedTerminal) => void }) {
  const initialPending = useRef(readPending(remote));
  const [open, setOpen] = useState(false);
  const [contextOpen, setContextOpen] = useState(!!pendingContinuation());
  const [contextLocked, setContextLocked] = useState(!!pendingContinuation());
  // ADR0530/ADR0532: new sessions always open in a built-in terminal (the phone asks the computer to).
  const [catalog, setCatalog] = useState<ProjectList | null>(() => (remote ? cachedRemoteCatalog : null));
  const [projectId, setProjectId] = useState("");
  const [directory, setDirectory] = useState(initialPending.current?.directory ?? "");
  const launchDirectory = directory;
  const [recentDirectories, setRecentDirectories] = useState(() => remote ? [] : readRecentDirectories());
  const [preset, setPreset] = useState<NewSessionPreset | null>(null);
  const [inheritConfig, setInheritConfig] = useState(false);
  const [tool, setTool] = useState<LaunchProgram>(initialPending.current ? initialPending.current.tool ?? "codex" : remote ? "codex" : "shell");
  const [modelConfig, setModelConfig] = useState<ModelConfigSummary | null | undefined>(undefined);
  const [addingConfig, setAddingConfig] = useState(false);
  const [busy, setBusy] = useState(false);
  const [reading, setReading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [status, setStatus] = useState<LaunchStatus | null>(initialPending.current ? { operation_id: initialPending.current.id, state: "outcome_unknown", error: "outcome_unknown" } : null);
  const operation = useRef<string | null>(initialPending.current?.id ?? null);
  const pendingLaunchMeta = useRef<{ directory: string; name: string; tool: ToolKind } | null>(null);
  // ADR0543: a folder-only preset (workspace "open in terminal") behaves like the plain "new session".
  const contextAvailable = !remote && !operation.current && (!!pendingContinuation() ||
    (tool !== "shell" && isContinuationTool(tool) && continuationAvailable && !!preset && !preset.folderOnly));
  const contextExpanded = contextAvailable && contextOpen;
  const operationDirectory = useRef(initialPending.current?.directory ?? "");
  const submitting = useRef(false);
  const mounted = useRef(true);
  const readVersion = useRef(0);
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; ++readVersion.current; }; }, []);
  const reload = async (seed?: NewSessionPreset | null) => {
    const version = ++readVersion.current;
    setReading(true); setError(null);
    try {
      const next = await listProjects(remote);
      if (!mounted.current || version !== readVersion.current) return;
      if (!next.recent_only) throw t("当前服务不支持新建会话，请在电脑更新客户端。");
      if (remote) cachedRemoteCatalog = next;
      setCatalog(next);
      const nextRemote = remoteDirectoryChoices(next);
      const matchedSeed = seed?.directory
        ? nextRemote.all.find((row) => row.available && row.path === seed.directory)
        : undefined;
      setProjectId((old) => matchedSeed?.value ?? (nextRemote.all.some((row) => row.value === old && row.available) ? old : nextRemote.all.find((row) => row.available)?.value ?? ""));
      if (!remote) {
        const recent = mergeRecentDirectories(readRecentDirectories(), next.projects.map(row => row.project.path));
        setRecentDirectories(recent);
        if (seed !== undefined && !operation.current) setDirectory(seed?.directory ?? recent[0] ?? "");
      }
      const seedToolAvailable = seed?.tool && next.tools.some((row) => row.tool === seed.tool && row.available) ? seed.tool : undefined;
      const nextTool = operation.current ? readPending(remote)?.tool ?? tool : (remote ? seedToolAvailable : seed?.tool) ?? (remote ? next.tools.some((row) => row.tool === tool && row.available) ? tool : next.tools.find((row) => row.available)?.tool ?? "codex" : "shell");
      setTool(nextTool);
      setModelConfig((old) => old === undefined ? null : old);
    } catch (error) { if (mounted.current && version === readVersion.current) { if (remote) cachedRemoteCatalog = null; setCatalog(null); setError(projectError(error)); } }
    finally { if (mounted.current && version === readVersion.current) setReading(false); }
  };
  const begin = (source?: NewSessionPreset) => {
    if (disabled || busy) return;
    // ADR0417: preload the lazy TerminalView chunk on desktop before the user clicks launch.
    if (!remote && onEmbedded && typeof window !== "undefined" && "__TAURI_INTERNALS__" in window) {
      void import("../workspace/TerminalView").catch(() => undefined);
    }
    const recovery = readPending(remote);
    if (recovery && !operation.current) {
      operation.current = recovery.id;
      operationDirectory.current = recovery.directory ?? "";
      setDirectory(recovery.directory ?? "");
      setStatus({ operation_id: recovery.id, state: "outcome_unknown", error: "outcome_unknown" });
    }
    if (!operation.current) {
      setContextOpen(!!pendingContinuation() || !!source?.compatibilityHelp); setContextLocked(!!pendingContinuation()); setPreset(source ?? null); setInheritConfig(!!source?.configSource); setModelConfig(undefined);
      if (remote && cachedRemoteCatalog) {
        setCatalog(cachedRemoteCatalog);
        const cached = remoteDirectoryChoices(cachedRemoteCatalog);
        const matchedSeed = source?.directory ? cached.all.find((row) => row.available && row.path === source.directory) : undefined;
        setProjectId((old) => matchedSeed?.value ?? (cached.all.some((row) => row.value === old && row.available) ? old : cached.all.find((row) => row.available)?.value ?? ""));
        if (source?.tool && cachedRemoteCatalog.tools.some((row) => row.tool === source.tool && row.available)) {
          setTool(source.tool);
        }
      }
    }
    setRecentDirectories(remote ? [] : readRecentDirectories()); setOpen(true); void reload(operation.current ? undefined : source ?? null);
  };
  useEffect(() => { if (openRequest) begin(openRequest.preset); }, [openRequest?.sequence]);
  const forgetDirectory = async (path: string) => {
    const version = readVersion.current;
    try {
      const next = await invoke<ProjectList>("recent_directory_forget", { request: { directory: path } });
      if (!mounted.current || version !== readVersion.current) return;
      setCatalog(next);
      removeRecentDirectory(path);
      setRecentDirectories(previous => previous.filter(value => value !== path));
      setDirectory(previous => previous === path ? "" : previous);
    } catch (error) { if (mounted.current && version === readVersion.current) setError(projectError(error)); }
  };
  const rememberConfirmedDirectory = () => {
    if (!remote && operationDirectory.current) setRecentDirectories(rememberDirectory(operationDirectory.current));
  };
  const confirmed = (result: LaunchStatus) => {
    if (!result || result.operation_id !== operation.current) throw new Error("unconfirmed launch");
    setStatus(result);
    if (result.state === "opened") {
      rememberConfirmedDirectory();
      const meta = pendingLaunchMeta.current;
      pendingLaunchMeta.current = null;
      operation.current = null; savePending(null, remote); setOpen(false); setStatus(null); announce(launchMessage(result));
      if (remote && meta) {
        onRemoteLaunched?.({
          operationId: result.operation_id,
          directory: meta.directory,
          name: meta.name,
          tool: meta.tool,
          terminalId: result.terminal_id ?? undefined,
          sessionId: result.session_id ?? undefined,
        });
      }
      // Discovery failure is separate from successful launch; never offer a second launch as recovery.
      void Promise.resolve().then(onCreated).catch(() => announce(t("窗口启动已确认，会话列表暂时无法刷新，请手动刷新。"), "warning"));
    } else if (result.state === "failed") { pendingLaunchMeta.current = null; operation.current = null; savePending(null, remote); }
  };
  const confirmedEmbedded = (result: WorkspaceOperation) => {
    if (!result || result.operation_id !== operation.current) throw new Error("unconfirmed embedded launch");
    if (result.state === "opened" && result.terminal) {
      rememberConfirmedDirectory();
      operation.current = null; savePending(null, remote); setOpen(false); setStatus(null); onEmbedded?.(result.terminal);
      announce(t("内置终端已创建。")); void Promise.resolve().then(onCreated).catch(() => undefined);
    } else { setStatus({ operation_id: result.operation_id, state: result.state, error: result.state === "outcome_unknown" ? "outcome_unknown" : result.error ?? null }); if (result.state === "failed") { operation.current = null; savePending(null, remote); } }
  };
  const submit = async (program: LaunchProgram = tool) => {
    if (contextExpanded || contextLocked || submitting.current || operation.current || !catalog || !(program === "shell" ? shellAllowed : allowed)) return;
    submitting.current = true; setBusy(true); setError(null); setStatus(null);
    const id = remoteOperationId(); operation.current = id;
    operationDirectory.current = remote ? "" : launchDirectory;
    savePending({ id, tool: program, ...(remote ? {} : { directory: launchDirectory }) }, remote);
    try {
      if (program === "shell") {
        if (!remote) { const result = await launchEmbeddedShell({ operation_id: id, directory: launchDirectory }); if (mounted.current) confirmedEmbedded(result); }
        return;
      }
      const configured = catalog.projects.find(row => row.available && row.project.path === launchDirectory);
      const remoteTarget = projectId.startsWith(WORKSPACE_ROOT_PREFIX)
        ? { workspace_root_id: projectId.slice(WORKSPACE_ROOT_PREFIX.length) }
        : { project_id: projectId };
      if (remote && selectedRemoteDirectory) {
        pendingLaunchMeta.current = { directory: selectedRemoteDirectory.path, name: selectedRemoteDirectory.name, tool: program };
      }
      const request: LaunchRequest = { operation_id: id, ...(remote ? remoteTarget : configured ? { project_id: configured.project.project_id } : { directory: launchDirectory }), tool: program, ...(inheritConfig && preset?.configSource && preset.tool === tool ? { config_source: preset.configSource } : modelConfig ? { model_config: { config_id: modelConfig.config_id, revision: modelConfig.revision } } : {}) };
      if (!remote) { const result = await launchEmbedded(request); if (mounted.current) confirmedEmbedded(result); }
      else { const result = await launchSession(request); if (mounted.current) confirmed(result); }
    }
    catch (error) { if (mounted.current) { setStatus({ operation_id: id, state: "outcome_unknown", error: "outcome_unknown" }); setError(projectError(error)); } }
    finally { submitting.current = false; if (mounted.current) setBusy(false); }
  };
  const query = async () => {
    if (!operation.current || submitting.current) return;
    submitting.current = true; setBusy(true); setError(null);
    try {
      if (!remote) { const result = await queryEmbedded(operation.current); if (mounted.current) confirmedEmbedded(result); }
      else { const result = await launchStatus(operation.current); if (mounted.current) confirmed(result); }
    }
    catch (error) { if (mounted.current) setError(projectError(error)); }
    finally { submitting.current = false; if (mounted.current) setBusy(false); }
  };
  const matchingConfigs = catalog?.model_configs?.filter((config) => config.tool === tool) ?? [];
  const configCurrent = !modelConfig || matchingConfigs.some((config) => config.config_id === modelConfig.config_id && config.revision === modelConfig.revision);
  const configValue = (config: ModelConfigSummary) => `${config.config_id}:${config.revision}`;
  const remoteDirectories = remoteDirectoryChoices(catalog);
  const selectedRemoteDirectory = remoteDirectories.all.find(row => row.value === projectId);
  const remoteDirectoryGroups: SelectGroup[] = [
    ...(remoteDirectories.workspaceRoots.length ? [{
      label: t("工作空间目录"),
      options: remoteDirectories.workspaceRoots.map((root) => ({
        value: `${WORKSPACE_ROOT_PREFIX}${root.root_id}`,
        label: `${root.name}${root.available ? "" : t("（不可用）")}`,
        detail: root.path,
        disabled: !root.available,
      })),
    }] : []),
    ...(remoteDirectories.recentProjects.length ? [{
      label: t("最近打开的目录"),
      options: remoteDirectories.recentProjects.map(({ project, available }) => ({
        value: project.project_id,
        label: `${project.name}${available ? "" : t("（不可用）")}`,
        detail: project.path,
        disabled: !available,
      })),
    }] : []),
  ];
  const remoteToolOptions: SelectOption[] = LAUNCH_TOOLS.map((value) => {
    const available = !!catalog?.tools.some((row) => row.tool === value && row.available);
    return {
      value,
      label: `${value === "claude" ? "Claude" : toolLabel(value)}${available ? "" : t("（未安装或不可用）")}`,
      disabled: !available,
    };
  });
  const remoteModelConfigOptions: SelectOption[] = [
    { value: "", label: t("本机默认配置") },
    ...(preset?.configSource && preset.tool === tool ? [{ value: "source", label: t("沿用来源会话配置") }] : []),
    ...matchingConfigs.map((config) => ({
      value: configValue(config),
      label: config.name,
      detail: config.model || undefined,
    })),
    ...(modelConfig && !configCurrent ? [{ value: configValue(modelConfig), label: t("所选配置已变化，请重新选择"), disabled: true }] : []),
  ];
  const fieldsDisabled = busy || contextLocked || (reading && !catalog) || !!operation.current;
  const directoryValid = !!launchDirectory && launchDirectory.length <= 32768 && !/[\u0000-\u001f\u007f]/u.test(launchDirectory);
  const shellAllowed = !remote && directoryValid;
  const noTools = !!catalog && !catalog.tools.some(row => row.available);
  const installable: InstallableTool[] = remote ? [] : (catalog?.tools ?? []).flatMap(row => !row.available && row.install_command ? [{ tool: row.tool, command: row.install_command }] : []);
  const allowed = !!catalog && (tool === "shell" || configCurrent) && (remote ? remoteDirectories.all.some(row => row.available && row.value === projectId) : directoryValid) && (tool === "shell" ? !remote : catalog.tools.some(row => row.available && row.tool === tool));
  const closeForm = () => { if (!busy) { setContextOpen(!!pendingContinuation()); ++readVersion.current; setReading(false); setOpen(false); } };
  const chooseDirectory = async () => {
    if (remote || busy || reading || operation.current) return;
    const version = ++readVersion.current;
    setReading(true); setError(null);
    try {
      const selected = await invoke<string | null>("project_choose_directory");
      if (mounted.current && version === readVersion.current && selected !== null) setDirectory(normalizeRecentDirectory(selected));
    } catch (error) { if (mounted.current && version === readVersion.current) setError(projectError(error)); }
    finally { if (mounted.current && version === readVersion.current) setReading(false); }
  };
  return <>{hideTrigger ? null : remote && compact
    ? <button type="button" className="icon-button remote-create-button" aria-label={t("新建会话")} title={t("新建会话")} disabled={disabled} onClick={() => begin()}><Icon name="plus" /></button>
    : <button className={`button ${compact ? "drawer-create" : "primary"}`} aria-label={compact ? t("新建会话") : undefined} disabled={disabled} onClick={() => begin()}><Icon name="plus" />{compact ? t("新建") : t("新建会话")}</button>}
    {open ? <Modal title={t("新建会话")} className="new-session-modal" onClose={closeForm}>
      <form className="form-stack new-session-form" onSubmit={(event) => { event.preventDefault(); void submit(); }}><div className="new-session-body">
      {error ? <Notice tone="warning">{error}</Notice> : null}
      {status ? <Notice tone={status.state === "failed" ? "warning" : "info"}>{launchMessage(status)}</Notice> : null}
      {reading && !catalog ? <p role="status">{t("正在读取目录…")}</p> : null}
      {remote && catalog && !remoteDirectories.all.length ? <Notice>{t("暂无可用目录，请先在电脑添加工作空间目录或新建终端选择目录。")}</Notice> : null}
      {remote && noTools ? <Notice>{t("电脑上还没有检测到 AI 工具，请先在电脑安装，再点“刷新目录”。")}</Notice> : null}
      <div className="new-session-fields">
        {remote ? <><div className="new-session-field new-session-field-full"><span className="new-session-label">{t("项目目录")}</span><SelectDropdown label={t("项目目录")} value={projectId} groups={remoteDirectoryGroups} placeholder={t("选择目录")} maxMenuHeight={340} search={{ label: t("搜索目录"), placeholder: t("搜索目录名称或路径"), empty: t("没有匹配的目录") }} disabled={fieldsDisabled} onChange={setProjectId} /></div>{selectedRemoteDirectory ? <p className="project-selected-path" title={selectedRemoteDirectory.path}>{selectedRemoteDirectory.path}</p> : null}</> : <>
          <ProjectDirectoryDropdown directory={directory} recentDirectories={recentDirectories} disabled={fieldsDisabled} onChooseNew={() => void chooseDirectory()} onSelect={setDirectory} onRemove={path => void forgetDirectory(path)} />
        </>}
        {remote ? <div className="new-session-field"><span className="new-session-label">{t("AI 工具")}</span><SelectDropdown label={t("AI 工具")} value={tool} options={remoteToolOptions} disabled={fieldsDisabled} onChange={(next) => { setTool(next as LaunchProgram); setModelConfig(null); setInheritConfig(false); }} /></div>
          : <label>{t("AI 工具")}<select aria-label={t("AI 工具")} value={tool} disabled={fieldsDisabled} onChange={(event) => { setTool(event.target.value as LaunchProgram); setModelConfig(null); setInheritConfig(false); }}><option value="shell">{t("普通 Shell（不启动 AI）")}</option>{LAUNCH_TOOLS.map((value) => <option key={value} value={value} disabled={!catalog?.tools.some((row) => row.tool === value && row.available)}>{value === "claude" ? "Claude" : toolLabel(value)}{catalog?.tools.some((row) => row.tool === value && row.available) ? "" : t("（未安装或不可用）")}</option>)}</select></label>}
        {tool !== "shell" ? <>
        {/* ADR0533: the explanation sits in the ⓘ beside the title; only live state stays visible. */}
        {remote ? <div className="new-session-field"><span className="new-session-label">{t("模型配置（可选）")}<SettingsHint title={t("模型配置")}><p>{t("不选择时使用本工具的本机默认配置；选择保存的配置只影响这个新窗口，不修改工具全局配置或其它软件。")}</p>{preset?.configSource ? <p>{t("默认沿用来源的配置目录，不修改源会话；运行时参数、项目配置和代理路由仍由工具决定。")}</p> : null}</SettingsHint></span><SelectDropdown label={t("模型配置（可选）")} value={inheritConfig && preset?.tool === tool ? "source" : modelConfig ? configValue(modelConfig) : ""} options={remoteModelConfigOptions} disabled={fieldsDisabled} onChange={(next) => { setInheritConfig(next === "source"); setModelConfig(matchingConfigs.find(config => configValue(config) === next) ?? null); }} /><button type="button" className="text-button remote-config-add" disabled={fieldsDisabled} onClick={() => setAddingConfig(true)}><Icon name="plus" />{t("添加模型配置")}</button></div>
          : <label><span className="new-session-label">{t("模型配置（可选）")}<SettingsHint title={t("模型配置")}><p>{t("不选择时使用本工具的本机默认配置；选择保存的配置只影响这个新窗口，不修改工具全局配置或其它软件。")}</p>{preset?.configSource ? <p>{t("默认沿用来源的配置目录，不修改源会话；运行时参数、项目配置和代理路由仍由工具决定。")}</p> : null}</SettingsHint></span><select aria-label={t("模型配置（可选）")} value={inheritConfig && preset?.tool === tool ? "source" : modelConfig ? configValue(modelConfig) : ""} disabled={fieldsDisabled} onChange={event => { setInheritConfig(event.target.value === "source"); setModelConfig(matchingConfigs.find(config => configValue(config) === event.target.value) ?? null); }}><option value="">{t("本机默认配置")}</option>{preset?.configSource && preset.tool === tool ? <option value="source">{t("沿用来源会话配置")}</option> : null}{matchingConfigs.map(config => <option key={config.config_id} value={configValue(config)}>{config.name}{config.model ? ` · ${config.model}` : ""}</option>)}{modelConfig && !configCurrent ? <option value={configValue(modelConfig)} disabled>{t("所选配置已变化，请重新选择")}</option> : null}</select></label>}
        {preset && !preset.configSource && !preset.folderOnly ? <p className="field-hint">{t("来源终端尚无可核验的 AI 配置，请选择工具和配置。")}</p> : null}
        </> : <p className="field-hint">{t("仅打开普通 Shell，不启动 AI，也不沿用来源的 AI 配置。内置终端会保留在会话列表中。")}</p>}
        {remote ? <p className="field-hint">{t("会话在电脑的 Vibe Keeper 内置终端中打开。")}</p> : null}

        <ToolInstallHelp tools={installable} none={noTools} disabled={fieldsDisabled || reading} canOpenTerminal={shellAllowed && !contextExpanded} onOpenTerminal={() => void submit("shell")} onRecheck={() => void reload()} announce={announce} />
        {contextAvailable ? <>
          <button type="button" className="text-button" disabled={busy || reading || contextLocked} onClick={() => setContextOpen(true)}>{t("上下文与兼容选择")}</button>
          {contextExpanded ? <>
            {preset?.compatibilityHelp && !pendingContinuation() ? <p>{t("暂时无法确认问题原因时，请先核对原会话；不会自动重发失败提示词。")}</p> : null}
            {continuationSources.length > 0 && !pendingContinuation() ? <label>{t("来源会话")}<select aria-label={t("来源会话")} disabled={contextLocked} value={preset?.continuationSource?.session_id ?? ""} onChange={event => { const chosen = continuationSources.find(source => source.continuationSource?.session_id === event.target.value); setPreset(previous => ({ directory: launchDirectory, ...previous, continuationSource: chosen?.continuationSource })); }}><option value="">{t("请选择明确会话")}</option>{continuationSources.map(source => <option key={source.continuationSource!.session_id} value={source.continuationSource!.session_id}>{source.tool} · {source.directory} · {source.continuationSource!.session_id}</option>)}</select></label> : null}
            {preset?.continuationSource || pendingContinuation() ? <ContinuationPanel request={tool !== "shell" && preset?.continuationSource ? { source: preset.continuationSource, failure_operation_id: null, tool, directory: launchDirectory, model_config: modelConfig ? { config_id: modelConfig.config_id, revision: modelConfig.revision } : null, config_source: inheritConfig ? preset.configSource ?? null : null } : null} onLock={setContextLocked} onOpened={result => {
              setContextOpen(false); setContextLocked(false); setOpen(false);
              announce(result.session_confirmation.state === "verified" ? t("原生分支已确认。") : t("终端已打开；新会话尚未确认。"), result.session_confirmation.state === "verified" ? "success" : "info");
              void Promise.resolve(onCreated()).catch(() => undefined);
              if (result.terminal && onEmbedded) void listEmbedded().then(entries => { const entry = entries.find(e => e.terminal.terminal_id === result.terminal!.terminal_id && e.terminal.host_generation === result.terminal!.host_generation); if (entry) onEmbedded(entry); }).catch(() => undefined);
            }} /> : <Notice>{t("来源不明确，无法导出历史。请选择明确会话，或返回空白新建。")}</Notice>}
            {!contextLocked ? <button type="button" className="button subtle" onClick={() => setContextOpen(false)}>{t("返回空白新建")}</button> : null}
          </> : null}
        </> : null}
      </div></div>
        <div className="modal-actions">{remote ? <button type="button" className="text-button new-session-refresh" disabled={busy || reading} onClick={() => void reload()}><Icon name="refresh" />{t("刷新目录")}</button> : null}<button type="button" className="button subtle" disabled={busy} onClick={closeForm}>{t("取消")}</button>{operation.current ? <button type="button" className="button primary" disabled={busy} onClick={() => void query()}>{busy ? t("正在处理…") : t("查询启动结果")}</button> : !contextExpanded && !contextLocked ? <button className="button primary" aria-label={remote ? t("在电脑内置终端创建") : t("在内置终端创建")} disabled={busy || (reading && !catalog) || !allowed}>{busy ? t("正在创建…") : remote ? t("在电脑内置终端创建") : t("在内置终端创建")}</button> : null}</div>
      </form>
    </Modal> : null}
    {open && remote && addingConfig && tool !== "shell" ? <RemoteModelConfigEditor tool={tool} onClose={() => setAddingConfig(false)} onSaved={(config) => {
      // ADR0578: stored on the computer; select it here and refresh the shared list.
      setAddingConfig(false); setInheritConfig(false); setModelConfig(config);
      setCatalog((old) => old ? { ...old, model_configs: [...(old.model_configs ?? []).filter((row) => row.config_id !== config.config_id), config] } : old);
      announce(t("配置已保存到电脑。")); void reload();
    }} /> : null}
  </>;
}
