import { test } from "@playwright/test";

import { catalogWebMcpLaunchOptions, verifyCatalogWebMcp } from "../support/catalog-webmcp";

test.use({ launchOptions: catalogWebMcpLaunchOptions });

test("should_scope_catalog_webmcp_to_the_authenticated_query_workspace", async ({ page }) => {
  await verifyCatalogWebMcp(page, { database: "postgres", password: "cassie-e2e-password" });
});
