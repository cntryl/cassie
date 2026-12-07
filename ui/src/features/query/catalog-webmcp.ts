import { getSession } from "@/shared/auth";

import { queryService } from "./query-service";

function catalogDatabase(input: unknown): string {
  if (
    input === null ||
    typeof input !== "object" ||
    Array.isArray(input) ||
    !Object.prototype.hasOwnProperty.call(input, "database") ||
    Object.keys(input).length !== 1 ||
    !("database" in input) ||
    typeof input.database !== "string" ||
    !input.database.trim()
  ) {
    throw new TypeError("Provide a nonempty database name as the only argument.");
  }
  return input.database.trim();
}

export function registerCatalogWebMcp(document: Document): (() => void) | undefined {
  const session = getSession();
  if (!session || !document.defaultView?.isSecureContext) return;

  const lifetime = new AbortController();
  const requireCurrentSession = (signal: AbortSignal) => {
    signal.throwIfAborted();
    if (getSession() !== session) throw new Error("The query workspace session ended.");
  };
  try {
    const context = document.modelContext;
    if (typeof context?.registerTool !== "function") return;
    const registration = context.registerTool(
      {
        name: "cassie_get_catalog",
        title: "Get Cassie catalog",
        description:
          "Read catalog metadata for one database. Use a database name from the schema browser.",
        annotations: { readOnlyHint: true, untrustedContentHint: true },
        inputSchema: {
          type: "object",
          properties: {
            database: { type: "string", minLength: 1, description: "The database name." },
          },
          required: ["database"],
          additionalProperties: false,
        },
        async execute(input: unknown, options?: WebMCP.ToolExecuteCallbackOptions) {
          const signal = options?.signal
            ? AbortSignal.any([lifetime.signal, options.signal])
            : lifetime.signal;
          requireCurrentSession(signal);
          const database = catalogDatabase(input);
          const catalog = await queryService.getSchema(database, { signal });
          requireCurrentSession(signal);
          return catalog;
        },
      },
      { signal: lifetime.signal },
    );
    void Promise.resolve(registration).catch(() => lifetime.abort());
  } catch {
    lifetime.abort();
  }
  return () => lifetime.abort();
}
