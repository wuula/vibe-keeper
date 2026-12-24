import { useMemo, useState } from "react";
import { copyText, CopyButton, IconButton } from "./ui";
import { translate as t } from "../i18n";

/**
 * ADR0462 (M12-T14): zero-network, XSS-safe React SVG Mermaid renderer for flowchart/graph,
 * sequenceDiagram and stateDiagram. Unsupported diagrams fall back cleanly to source view.
 */
export type ParsedFlowNode = { id: string; label: string; shape: "rect" | "round" | "diamond" };
export type ParsedFlowEdge = { from: string; to: string; label?: string; dashed?: boolean };
export type ParsedFlowDiagram = { kind: "flow"; horizontal: boolean; nodes: ParsedFlowNode[]; edges: ParsedFlowEdge[] };
export type ParsedSequenceDiagram = { kind: "sequence"; actors: string[]; messages: { from: string; to: string; label: string; dashed: boolean }[] };
export type ParsedMermaid = ParsedFlowDiagram | ParsedSequenceDiagram;

function parseNodeToken(raw: string): ParsedFlowNode {
  const trimmed = raw.trim();
  const patterns: [RegExp, ParsedFlowNode["shape"]][] = [
    [/^([A-Za-z0-9_.-]+)\s*\["?([^"\]]+)"?\]$/, "rect"],
    [/^([A-Za-z0-9_.-]+)\s*\("?([^")]+)"?\)$/, "round"],
    [/^([A-Za-z0-9_.-]+)\s*\{"?([^"}]+)"?\}$/, "diamond"],
    [/^([A-Za-z0-9_.-]+)\s*\(\("?([^")]+)"?\)\)$/, "round"],
  ];
  for (const [re, shape] of patterns) {
    const m = re.exec(trimmed);
    if (m) return { id: m[1], label: m[2].trim(), shape };
  }
  const clean = trimmed.replace(/^["']|["']$/g, "");
  return { id: clean, label: clean === "[*]" ? "●" : clean, shape: clean === "[*]" ? "round" : "rect" };
}

export function parseMermaidDiagram(source: string): ParsedMermaid | null {
  const lines = source.split(/\r?\n/).map(line => line.trim()).filter(line => line && !line.startsWith("%%"));
  if (!lines.length || lines.length > 200) return null;
  const header = lines[0];

  if (/^sequenceDiagram\b/i.test(header)) {
    const actors: string[] = [];
    const addActor = (name: string) => { if (name && !actors.includes(name)) actors.push(name); };
    const messages: ParsedSequenceDiagram["messages"] = [];
    for (const line of lines.slice(1)) {
      const part = /^(?:participant|actor)\s+([A-Za-z0-9_.-]+)(?:\s+as\s+(.+))?$/i.exec(line);
      if (part) { addActor(part[1]); continue; }
      const msg = /^([A-Za-z0-9_.]+)\s*(-->>|->>|-->|->)\s*([A-Za-z0-9_.]+)\s*:\s*(.*)$/.exec(line);
      if (msg) {
        addActor(msg[1]); addActor(msg[3]);
        messages.push({ from: msg[1], to: msg[3], label: msg[4].trim(), dashed: msg[2].startsWith("--") });
      }
    }
    return actors.length && messages.length ? { kind: "sequence", actors, messages } : null;
  }

  const flowHeader = /^(?:flowchart|graph)\s+(TD|TB|LR|RL|BT)\b/i.exec(header);
  const stateHeader = /^stateDiagram(?:-v2)?\b/i.test(header);
  if (!flowHeader && !stateHeader) return null;

  const horizontal = flowHeader ? /LR|RL/i.test(flowHeader[1]) : false;
  const nodesMap = new Map<string, ParsedFlowNode>();
  const edges: ParsedFlowEdge[] = [];
  const upsert = (node: ParsedFlowNode) => {
    const existing = nodesMap.get(node.id);
    if (!existing || (existing.label === existing.id && node.label !== node.id)) nodesMap.set(node.id, node);
  };

  for (const line of lines.slice(1)) {
    if (/^(?:subgraph|end|classDef|class|style|direction)\b/i.test(line)) continue;
    const edgeMatch = /^(.+?)\s*(-->|-.->|==>|--)\s*(?:\|([^|]+)\|\s*)?(.+?)(?:\s*:\s*(.+))?$/.exec(line);
    if (edgeMatch) {
      const left = parseNodeToken(edgeMatch[1]);
      const right = parseNodeToken(edgeMatch[4]);
      upsert(left); upsert(right);
      edges.push({
        from: left.id,
        to: right.id,
        label: (edgeMatch[3] ?? edgeMatch[5])?.trim() || undefined,
        dashed: edgeMatch[2].includes("."),
      });
    }
  }
  const nodes = [...nodesMap.values()];
  return nodes.length && edges.length ? { kind: "flow", horizontal, nodes, edges } : null;
}

function FlowSvg({ diagram }: { diagram: ParsedFlowDiagram }) {
  // Simple deterministic layered layout (BFS levels from roots).
  const indeg = new Map<string, number>(diagram.nodes.map(n => [n.id, 0]));
  const adj = new Map<string, string[]>(diagram.nodes.map(n => [n.id, []]));
  for (const e of diagram.edges) {
    adj.get(e.from)?.push(e.to);
    indeg.set(e.to, (indeg.get(e.to) ?? 0) + 1);
  }
  const level = new Map<string, number>();
  const queue = diagram.nodes.filter(n => (indeg.get(n.id) ?? 0) === 0).map(n => n.id);
  if (!queue.length && diagram.nodes.length) queue.push(diagram.nodes[0].id);
  for (const id of queue) level.set(id, 0);
  let head = 0;
  while (head < queue.length) {
    const cur = queue[head++];
    const curLvl = level.get(cur) ?? 0;
    for (const next of adj.get(cur) ?? []) {
      if (!level.has(next)) { level.set(next, curLvl + 1); queue.push(next); }
    }
  }
  for (const n of diagram.nodes) if (!level.has(n.id)) level.set(n.id, 0);

  const layers = new Map<number, ParsedFlowNode[]>();
  for (const n of diagram.nodes) {
    const l = level.get(n.id) ?? 0;
    const list = layers.get(l) ?? [];
    list.push(n);
    layers.set(l, list);
  }
  const nodeW = 148, nodeH = 38, gapX = 54, gapY = 48, pad = 24;
  const pos = new Map<string, { x: number; y: number }>();
  let maxX = 0, maxY = 0;
  for (const [lvl, list] of [...layers.entries()].sort((a, b) => a[0] - b[0])) {
    list.forEach((node, idx) => {
      const x = diagram.horizontal ? pad + lvl * (nodeW + gapX) : pad + idx * (nodeW + gapX);
      const y = diagram.horizontal ? pad + idx * (nodeH + gapY) : pad + lvl * (nodeH + gapY);
      pos.set(node.id, { x, y });
      maxX = Math.max(maxX, x + nodeW + pad);
      maxY = Math.max(maxY, y + nodeH + pad);
    });
  }
  return <svg className="mermaid-svg" viewBox={`0 0 ${Math.max(220, maxX)} ${Math.max(100, maxY)}`} role="img" aria-label={t("Mermaid 图表")}>
    <defs>
      <marker id="vk-arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse">
        <path d="M 0 1 L 10 5 L 0 9 z" fill="currentColor" />
      </marker>
    </defs>
    {diagram.edges.map((edge, idx) => {
      const a = pos.get(edge.from), b = pos.get(edge.to);
      if (!a || !b) return null;
      const x1 = diagram.horizontal ? a.x + nodeW : a.x + nodeW / 2;
      const y1 = diagram.horizontal ? a.y + nodeH / 2 : a.y + nodeH;
      const x2 = diagram.horizontal ? b.x : b.x + nodeW / 2;
      const y2 = diagram.horizontal ? b.y + nodeH / 2 : b.y;
      const mx = (x1 + x2) / 2, my = (y1 + y2) / 2;
      return <g key={idx} className="mermaid-edge">
        <line x1={x1} y1={y1} x2={x2} y2={y2} stroke="currentColor" strokeWidth="1.4" strokeDasharray={edge.dashed ? "5 4" : undefined} markerEnd="url(#vk-arrow)" />
        {edge.label ? <text x={mx} y={my - 4} textAnchor="middle" className="mermaid-edge-label">{edge.label}</text> : null}
      </g>;
    })}
    {diagram.nodes.map(node => {
      const p = pos.get(node.id)!;
      return <g key={node.id} className="mermaid-node">
        {node.shape === "diamond"
          ? <polygon points={`${p.x + nodeW / 2},${p.y - 4} ${p.x + nodeW + 4},${p.y + nodeH / 2} ${p.x + nodeW / 2},${p.y + nodeH + 4} ${p.x - 4},${p.y + nodeH / 2}`} />
          : <rect x={p.x} y={p.y} width={nodeW} height={nodeH} rx={node.shape === "round" ? 19 : 6} />}
        <text x={p.x + nodeW / 2} y={p.y + nodeH / 2 + 4} textAnchor="middle">{node.label.slice(0, 22)}</text>
      </g>;
    })}
  </svg>;
}

function SequenceSvg({ diagram }: { diagram: ParsedSequenceDiagram }) {
  const colW = 140, pad = 28, headerH = 34, rowH = 38;
  const width = Math.max(260, pad * 2 + diagram.actors.length * colW);
  const height = pad * 2 + headerH + diagram.messages.length * rowH + 20;
  const xOf = (actor: string) => pad + diagram.actors.indexOf(actor) * colW + colW / 2;
  return <svg className="mermaid-svg" viewBox={`0 0 ${width} ${height}`} role="img" aria-label={t("Mermaid 时序图")}>
    <defs>
      <marker id="vk-seq-arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse">
        <path d="M 0 1 L 10 5 L 0 9 z" fill="currentColor" />
      </marker>
    </defs>
    {diagram.actors.map(actor => {
      const cx = xOf(actor);
      return <g key={actor} className="mermaid-node">
        <line x1={cx} y1={pad + headerH} x2={cx} y2={height - pad} stroke="var(--border)" strokeDasharray="4 4" />
        <rect x={cx - 52} y={pad} width={104} height={headerH} rx={6} />
        <text x={cx} y={pad + 21} textAnchor="middle">{actor.slice(0, 14)}</text>
      </g>;
    })}
    {diagram.messages.map((msg, idx) => {
      const x1 = xOf(msg.from), x2 = xOf(msg.to);
      const y = pad + headerH + 24 + idx * rowH;
      return <g key={idx} className="mermaid-edge">
        <line x1={x1} y1={y} x2={x2} y2={y} stroke="currentColor" strokeWidth="1.4" strokeDasharray={msg.dashed ? "5 4" : undefined} markerEnd="url(#vk-seq-arrow)" />
        <text x={(x1 + x2) / 2} y={y - 6} textAnchor="middle" className="mermaid-edge-label">{msg.label.slice(0, 32)}</text>
      </g>;
    })}
  </svg>;
}

export function MermaidDiagram({ source, announce }: { source: string; announce: (message: string) => void }) {
  const parsed = useMemo(() => parseMermaidDiagram(source), [source]);
  const [showSource, setShowSource] = useState(false);
  return <div className="markdown-code mermaid-block">
    <div className="markdown-code-toolbar">
      <span>Mermaid</span>
      <div className="mermaid-toolbar-actions">
        {parsed ? <IconButton icon={showSource ? "eye" : "code"} className="compact" label={showSource ? t("查看图表") : t("查看源码")} onClick={() => setShowSource(v => !v)} /> : null}
        <CopyButton className="compact" label={t("复制代码")} copy={() => copyText(source, announce)} />
      </div>
    </div>
    {parsed && !showSource
      ? <div className="mermaid-canvas">{parsed.kind === "flow" ? <FlowSvg diagram={parsed} /> : <SequenceSvg diagram={parsed} />}</div>
      : <pre><code>{source}</code></pre>}
  </div>;
}
