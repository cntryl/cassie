import { type Schema, schema } from "@askrjs/schema";

import { getSession } from "@/shared/auth";

import { queryService } from "./query-service";
import { MAX_PERSISTED_SQL_CHARS, type PersistedQueryTab } from "./query-tabs";

const database = schema.string({
  description: "Database name from the schema browser or cassie_list_databases.",
  minLength: 1,
  pattern: "\\S",
});
const sql = schema.string({ description: "The SQL statement.", minLength: 1, pattern: "\\S" });
const draftSql = schema.string({
  description: "SQL to place in a new query draft.",
  minLength: 1,
  maxLength: MAX_PERSISTED_SQL_CHARS,
  pattern: "\\S",
});

type PreparedDraft = Pick<PersistedQueryTab, "id" | "title" | "database">;
type PrepareDraft = (database: string, sql: string) => PreparedDraft;

export function registerQueryWebMcp(
  document: Document,
  prepareDraft: PrepareDraft,
): (() => void) | undefined {
  const session = getSession();
  if (!session || !document.defaultView?.isSecureContext) return;

  const lifetime = new AbortController();
  const requireCurrentSession = (signal: AbortSignal) => {
    signal.throwIfAborted();
    if (getSession() !== session) throw new Error("The query workspace session ended.");
  };

  function tool<T>(
    metadata: Pick<WebMCP.ModelContextTool, "name" | "title" | "description" | "annotations">,
    inputSchema: Schema<T>,
    run: (input: T, signal: AbortSignal) => unknown,
  ): WebMCP.ModelContextTool {
    return {
      ...metadata,
      inputSchema: inputSchema.jsonSchema,
      async execute(input: unknown, options?: WebMCP.ToolExecuteCallbackOptions) {
        const signal = options?.signal
          ? AbortSignal.any([lifetime.signal, options.signal])
          : lifetime.signal;
        requireCurrentSession(signal);
        const parsed = inputSchema.safeParse(input);
        if (!parsed.success) throw new TypeError("Provide the tool's required arguments.");
        const result = await run(parsed.data, signal);
        requireCurrentSession(signal);
        return result;
      },
    };
  }

  try {
    const context = document.modelContext;
    if (typeof context?.registerTool !== "function") return;
    const readOnly = { readOnlyHint: true, untrustedContentHint: true };
    const tools = [
      tool(
        {
          name: "cassie_list_databases",
          title: "List Cassie databases",
          description: "List the databases available to the current Cassie session.",
          annotations: readOnly,
        },
        schema.object({}, { additionalProperties: false }),
        async (_, signal) => ({
          databases: (await queryService.listDatabases({ signal })).map(({ name }) => name),
        }),
      ),
      tool(
        {
          name: "cassie_get_catalog",
          title: "Get Cassie catalog",
          description: "Read catalog metadata for one database.",
          annotations: readOnly,
        },
        schema.object({ database }, { additionalProperties: false }),
        ({ database }, signal) => queryService.getSchema(database.trim(), { signal }),
      ),
      tool(
        {
          name: "cassie_validate_sql",
          title: "Validate Cassie SQL",
          description: "Validate a SQL statement and return its result columns without running it.",
          annotations: readOnly,
        },
        schema.object({ database, sql }, { additionalProperties: false }),
        ({ database, sql }, signal) =>
          queryService.validate(database.trim(), sql, crypto.randomUUID(), { signal }),
      ),
      tool(
        {
          name: "cassie_prepare_query",
          title: "Prepare a Cassie query draft",
          description: "Open a new query draft for the operator to review.",
          annotations: { readOnlyHint: false, untrustedContentHint: true },
        },
        schema.object({ database, sql: draftSql }, { additionalProperties: false }),
        async ({ database, sql }, signal) => {
          const name = database.trim();
          const available = await queryService.listDatabases({ signal });
          requireCurrentSession(signal);
          if (!available.some((item) => item.name === name)) {
            throw new Error("The selected database is unavailable.");
          }
          return prepareDraft(name, sql);
        },
      ),
    ];
    const ready = Promise.all(
      tools.map(async (definition) =>
        context.registerTool(definition, { signal: lifetime.signal }),
      ),
    ).catch(() => lifetime.abort());
    try {
      context.waitForToolsUntil?.(ready);
    } catch {
      // Readiness is optional. The registration promises still own their outcome.
    }
  } catch {
    lifetime.abort();
  }
  return () => lifetime.abort();
}
