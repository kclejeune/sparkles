import { llmsRoute } from "@cloudflare/nimbus-docs/agent-endpoints";
import { config } from "virtual:nimbus/config";
import { MUSEUM_ID, MUSEUM_TASKS, routeOf } from "../lib/docs-manifest";

export const { GET } = llmsRoute({
  body(index) {
    const museum = new URL(routeOf(MUSEUM_ID), config.site);
    const tasks = MUSEUM_TASKS.map(({ label, anchor }) => `- [${label}](${museum}#${anchor})`);
    return [
      index.trimEnd(),
      "",
      "## Museum tutorial",
      "",
      "Follow one correction through branch review, query results and the evidence behind an earlier answer.",
      "",
      `[Load the collection](${museum}#load-the-collection) first. Run the steps in order in the same shell.`,
      "",
      ...tasks,
      "",
      `WebMCP searches this documentation. [Sparkles MCP](${new URL("/ai/#mcp-server", config.site)}) connects to a dataset.`,
      "",
    ].join("\n");
  },
});
