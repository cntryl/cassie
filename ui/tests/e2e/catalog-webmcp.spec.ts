import { test } from "@playwright/test";

import {
  catalogWebMcpLaunchOptions,
  verifyCatalogWebMcp,
  verifyReviewedDatabaseForm,
  verifyWorkspaceQueryTools,
} from "../support/catalog-webmcp";

test.use({ launchOptions: catalogWebMcpLaunchOptions });
const fixture = { database: "postgres", password: "cassie-e2e-password" };

test("should_scope_catalog_webmcp_to_the_authenticated_query_workspace", async ({ page }) => {
  await verifyCatalogWebMcp(page, fixture);
});

test("should_prepare_a_query_without_executing_or_replacing_drafts", async ({ page }) => {
  await verifyWorkspaceQueryTools(page, fixture);
});

test("should_wait_for_the_operator_to_create_a_prefilled_database", async ({ page }) => {
  await verifyReviewedDatabaseForm(page, fixture);
});
