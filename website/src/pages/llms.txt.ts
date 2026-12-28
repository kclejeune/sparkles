import { llmsRoute } from "@cloudflare/nimbus-docs/agent-endpoints";
import { config } from "virtual:nimbus/config";

export const { GET } = llmsRoute({
  body(index) {
    return [
      index.trimEnd(),
      "",
      `WebMCP searches this documentation. [Sparkles MCP](${new URL("/features/mcp-and-ask/#mcp-server", config.site)}) connects to a dataset.`,
      "",
    ].join("\n");
  },
});
