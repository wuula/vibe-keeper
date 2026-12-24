import { describe, expect, it } from "vitest";
import { parseMermaidDiagram } from "./MermaidDiagram";

describe("ADR0462 local Mermaid parser", () => {
  it("parses flowchart and sequence diagrams safely", () => {
    const flow = parseMermaidDiagram("flowchart LR\n  A[Start] --> B{Check}\n  B -->|ok| C(Done)\n");
    expect(flow?.kind).toBe("flow");
    if (flow?.kind === "flow") {
      expect(flow.horizontal).toBe(true);
      expect(flow.nodes.map(n => n.label)).toEqual(["Start", "Check", "Done"]);
      expect(flow.edges[1].label).toBe("ok");
    }

    const seq = parseMermaidDiagram("sequenceDiagram\n  User->>App: Save\n  App-->>User: OK\n");
    expect(seq?.kind).toBe("sequence");
    if (seq?.kind === "sequence") {
      expect(seq.actors).toEqual(["User", "App"]);
      expect(seq.messages[1].dashed).toBe(true);
    }

    expect(parseMermaidDiagram("unsupportedDiagram\n  foo")).toBeNull();
  });
});
