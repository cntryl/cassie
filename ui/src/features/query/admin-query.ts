import { defineQuery, queryScope } from "@askrjs/askr/data";

import type { DatabaseSummary } from "@/adapters";

import { queryService } from "./query-service";

export const adminQueries = queryScope("admin");

export const databaseListQuery = defineQuery<Record<string, never>, DatabaseSummary[]>({
  key: () => adminQueries.key("databases"),
  fetch: (_input, { signal }) => queryService.listDatabases({ signal }),
});
