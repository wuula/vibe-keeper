/**
 * ADR0461 (M12-T10): lightweight, zero-LSP document symbol outline extractor for Go to Symbol
 * (`@` / ⌘⇧O) and editor breadcrumbs. Runs in linear time over the document lines.
 */
export type SymbolKind = "function" | "class" | "interface" | "type" | "struct" | "enum" | "trait" | "impl" | "mod" | "heading" | "section";

export type DocumentSymbol = {
  name: string;
  kind: SymbolKind;
  line: number;
  column: number;
  depth: number;
};

const MAX_SYMBOLS = 500;
const MAX_LINES = 25_000;

export function symbolKindBadge(kind: SymbolKind): string {
  switch (kind) {
    case "function": return "fn";
    case "class": return "cls";
    case "interface": return "iface";
    case "type": return "type";
    case "struct": return "struct";
    case "enum": return "enum";
    case "trait": return "trait";
    case "impl": return "impl";
    case "mod": return "mod";
    case "heading": return "#";
    case "section": return "§";
  }
}

export function extractSymbols(fileName: string, text: string): DocumentSymbol[] {
  const ext = fileName.includes(".") ? fileName.slice(fileName.lastIndexOf(".") + 1).toLowerCase() : "";
  const lines = text.split(/\r?\n/);
  const limit = Math.min(lines.length, MAX_LINES);
  const out: DocumentSymbol[] = [];
  const push = (name: string, kind: SymbolKind, line: number, raw: string, depth = 0) => {
    if (out.length >= MAX_SYMBOLS || !name) return;
    const column = Math.max(1, raw.indexOf(name) + 1);
    out.push({ name, kind, line, column, depth });
  };

  if (ext === "md" || ext === "markdown" || ext === "mdx") {
    let fenced = false;
    for (let i = 0; i < limit; i += 1) {
      const line = lines[i];
      if (/^\s*(?:```|~~~)/.test(line)) { fenced = !fenced; continue; }
      if (fenced) continue;
      const heading = /^(#{1,6})\s+(.+?)\s*#*$/.exec(line);
      if (heading) push(heading[2].trim(), "heading", i + 1, line, heading[1].length - 1);
    }
    return out;
  }

  if (ext === "rs") {
    for (let i = 0; i < limit; i += 1) {
      const line = lines[i];
      const indent = line.length - line.trimStart().length;
      const m = /^\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?(?:unsafe\s+)?(?:const\s+)?(?:extern\s+"[^"]*"\s+)?(fn|struct|enum|trait|type|mod)\s+([A-Za-z_][A-Za-z0-9_]*)/.exec(line);
      if (m) {
        const kind = m[1] === "fn" ? "function" : m[1] as SymbolKind;
        push(m[2], kind, i + 1, line, Math.floor(indent / 4));
        continue;
      }
      const implMatch = /^\s*(?:unsafe\s+)?impl(?:<[^>]*>)?\s+([^{;]+?)\s*(?:where|\{|$)/.exec(line);
      if (implMatch) push(implMatch[1].trim(), "impl", i + 1, line, Math.floor(indent / 4));
    }
    return out;
  }

  if (ext === "py") {
    for (let i = 0; i < limit; i += 1) {
      const line = lines[i];
      const indent = line.length - line.trimStart().length;
      const m = /^\s*(?:async\s+)?(def|class)\s+([A-Za-z_][A-Za-z0-9_]*)/.exec(line);
      if (m) push(m[2], m[1] === "def" ? "function" : "class", i + 1, line, Math.floor(indent / 4));
    }
    return out;
  }

  if (ext === "go") {
    for (let i = 0; i < limit; i += 1) {
      const line = lines[i];
      const fn = /^func\s+(?:\([^)]+\)\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*\(/.exec(line);
      if (fn) { push(fn[1], "function", i + 1, line, 0); continue; }
      const ty = /^type\s+([A-Za-z_][A-Za-z0-9_]*)\s+(struct|interface)\b/.exec(line);
      if (ty) push(ty[1], ty[2] === "struct" ? "struct" : "interface", i + 1, line, 0);
    }
    return out;
  }

  if (ext === "toml" || ext === "ini") {
    for (let i = 0; i < limit; i += 1) {
      const line = lines[i];
      const sec = /^\s*\[\[?([^\]]+)\]\]?\s*$/.exec(line);
      if (sec) push(sec[1].trim(), "section", i + 1, line, 0);
    }
    return out;
  }

  // TS / JS / TSX / JSX / fallback C-like languages
  for (let i = 0; i < limit; i += 1) {
    const line = lines[i];
    const indent = line.length - line.trimStart().length;
    const decl = /^\s*(?:export\s+(?:default\s+)?)?(?:declare\s+)?(?:abstract\s+)?(?:async\s+)?(function\*?|class|interface|type|enum)\s+([A-Za-z_$][A-Za-z0-9_$]*)/.exec(line);
    if (decl) {
      const rawKind = decl[1].startsWith("function") ? "function" : decl[1] as SymbolKind;
      push(decl[2], rawKind, i + 1, line, Math.floor(indent / 2));
      continue;
    }
    const arrow = /^\s*(?:export\s+)?(?:const|let|var)\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*(?::[^=]+)?=\s*(?:async\s*)?(?:\([^)]*\)|[A-Za-z_$][A-Za-z0-9_$]*)\s*=>/.exec(line);
    if (arrow) push(arrow[1], "function", i + 1, line, Math.floor(indent / 2));
  }
  return out;
}

/** Returns the closest symbol at or before `line`, for breadcrumbs. */
export function activeSymbolAtLine(symbols: readonly DocumentSymbol[], line: number): DocumentSymbol | null {
  let active: DocumentSymbol | null = null;
  for (const sym of symbols) {
    if (sym.line <= line) active = sym;
    else break;
  }
  return active;
}
