import { expect, type Page } from "@playwright/test";

export const catalogWebMcpLaunchOptions = {
  args: ["--enable-features=WebMCP,WebMCPTesting"],
};

const catalogToolName = "cassie_get_catalog";
const catalogPath = "/api/v1/admin/catalog";
const databasePath = "/api/v1/admin/databases";
const validatePath = "/api/v1/admin/query-validations";
const listToolName = "cassie_list_databases";
const validateToolName = "cassie_validate_sql";
const draftToolName = "cassie_prepare_query";
const createToolName = "cassie_prepare_create_database";
const queryWorkspaceKey = "cassie.query-workspace.v1:root";
const workspaceTools = [catalogToolName, listToolName, draftToolName, validateToolName].sort();

type Fixture = { database: string; password: string };

function localTools(page: Page) {
  return page.evaluate(async () => {
    const modelContext = document.modelContext;
    if (!modelContext) throw new Error("Expected native WebMCP in Chromium");
    return (await modelContext.getTools())
      .filter((tool) => (tool.source ?? tool.window) === window)
      .map(({ name, annotations }) => ({ name, annotations }));
  });
}

function invokeTool(page: Page, name: string, input: object = {}) {
  return page.evaluate(
    async ({ input, name }) => {
      const modelContext = document.modelContext;
      if (!modelContext) throw new Error("Expected native WebMCP in Chromium");
      const tool = (await modelContext.getTools()).find(
        (entry) => entry.name === name && (entry.source ?? entry.window) === window,
      );
      if (!tool) throw new Error(`Tool ${name} is unavailable`);
      const response = await modelContext.executeTool(tool, input, {
        signal: new AbortController().signal,
      });
      return response === null ? null : (JSON.parse(response) as unknown);
    },
    { input, name },
  );
}

async function openWorkspace(page: Page, password: string) {
  await page.goto("/");
  await expect(page.getByRole("heading", { name: "Sign in" })).toBeVisible();
  expect(await localTools(page)).toEqual([]);
  await page.getByLabel("Username").fill("root");
  await page.getByLabel("Password").fill(password);
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect
    .poll(async () => (await localTools(page)).map(({ name }) => name).sort())
    .toEqual(workspaceTools);
}

export async function verifyCatalogWebMcp(page: Page, { database, password }: Fixture) {
  // Arrange
  const adminRequests: { path: string; method: string }[] = [];
  page.on("request", (request) => {
    const path = new URL(request.url()).pathname;
    if (path.startsWith("/api/v1/admin/")) adminRequests.push({ path, method: request.method() });
  });
  await openWorkspace(page, password);
  expect(
    (await localTools(page)).find(({ name }) => name === catalogToolName)?.annotations,
  ).toMatchObject({ readOnlyHint: true, untrustedContentHint: true });

  // Act
  const schema = await invokeTool(page, catalogToolName, { database });
  const readRequests = adminRequests.filter(({ path }) => path === catalogPath);
  await expect(invokeTool(page, catalogToolName, { database: " " })).rejects.toThrow();
  await expect(invokeTool(page, catalogToolName, { database: 17 })).rejects.toThrow();
  await expect(invokeTool(page, catalogToolName, { database, sql: "SELECT 1" })).rejects.toThrow();
  expect(adminRequests.filter(({ path }) => path === catalogPath)).toEqual(readRequests);

  const unknownDatabase = "webmcp_missing_database";
  const missingResponse = page.waitForResponse(
    (response) => new URL(response.url()).searchParams.get("database") === unknownDatabase,
  );
  await expect(invokeTool(page, catalogToolName, { database: unknownDatabase })).rejects.toThrow();
  expect((await missingResponse).status()).toBe(404);

  const isCatalog = (request: { url(): string }) => new URL(request.url()).pathname === catalogPath;
  await page.route(isCatalogUrl, () => {
    // Leave the catalog request pending until the workspace cancels its fetch.
  });
  const catalogStarted = page.waitForRequest(isCatalog);
  const catalogCanceled = page.waitForEvent("requestfailed", isCatalog);
  const pending = invokeTool(page, catalogToolName, { database }).then(
    () => "resolved",
    () => "rejected",
  );
  await catalogStarted;
  await page.evaluate(() => {
    document.documentElement.dataset.webmcpTestDocument = "same-document";
  });
  const signOut = page.getByRole("link", { name: "Sign out", includeHidden: true });
  if (!(await signOut.isVisible())) {
    await page.getByRole("button", { name: "Toggle schema browser" }).click();
  }
  await signOut.click();

  // Assert
  expect(schema).toMatchObject({
    databases: [{ id: database, label: database, namespaces: expect.any(Array) }],
  });
  expect(readRequests).toEqual([{ path: catalogPath, method: "GET" }]);
  expect(adminRequests.every(({ method }) => method === "GET")).toBe(true);
  await expect(page).toHaveURL(/\/login\?signed_out=1/);
  expect(await page.evaluate(() => document.documentElement.dataset.webmcpTestDocument)).toBe(
    "same-document",
  );
  await expect.poll(() => localTools(page)).toEqual([]);
  expect(await pending).toBe("rejected");
  expect((await catalogCanceled).failure()?.errorText).toBe("net::ERR_ABORTED");
  expect((await page.request.get(catalogPath, { params: { database } })).status()).toBe(401);
}

export async function verifyWorkspaceQueryTools(page: Page, { database, password }: Fixture) {
  // Arrange
  const existing = {
    id: "operator-query",
    ordinal: 1,
    title: "Operator Query",
    database,
    sql: "SELECT 5;",
  };
  await page.addInitScript(
    ({ key, tab }) => {
      sessionStorage.setItem(key, JSON.stringify({ version: 1, tabs: [tab], activeTabId: tab.id }));
    },
    { key: queryWorkspaceKey, tab: existing },
  );
  const writes: string[] = [];
  page.on("request", (request) => {
    const path = new URL(request.url()).pathname;
    if (path.startsWith("/api/v1/admin/") && request.method() !== "GET") writes.push(path);
  });
  await openWorkspace(page, password);

  // Act
  const databases = await invokeTool(page, listToolName);
  const sql = "SELECT 17 AS draft_value;\n";
  await expect(invokeTool(page, validateToolName, { database, sql: " " })).rejects.toThrow();
  expect(writes).toEqual([]);
  const checked = await invokeTool(page, validateToolName, { database, sql });
  await expect(
    invokeTool(page, draftToolName, { database: "webmcp_missing_database", sql }),
  ).rejects.toThrow();
  const draft = await invokeTool(page, draftToolName, { database, sql });

  // Assert
  expect(databases).toMatchObject({ databases: expect.arrayContaining([database]) });
  expect(checked).toMatchObject({ command: "SELECT", columns: expect.any(Array), valid: true });
  expect(draft).toMatchObject({ id: expect.any(String), database, title: "Query 2" });
  const { id } = draft as { id: string };
  expect(id).not.toBe(existing.id);
  await expect
    .poll(() =>
      page.evaluate(
        (key) => JSON.parse(sessionStorage.getItem(key) ?? "null") as unknown,
        queryWorkspaceKey,
      ),
    )
    .toMatchObject({
      activeTabId: id,
      tabs: [existing, { id, ordinal: 2, database, title: "Query 2", sql }],
    });
  await expect(
    page.locator('[data-query-page]:visible [data-query-editor="monaco"]'),
  ).toContainText("draft_value");
  expect(writes).toEqual([validatePath]);
}

export async function verifyReviewedDatabaseForm(page: Page, { password }: Fixture) {
  // Arrange
  const name = `webmcp_review_${crypto.randomUUID().replace(/-/g, "")}`;
  const writes: unknown[] = [];
  page.on("request", (request) => {
    if (new URL(request.url()).pathname === databasePath && request.method() === "POST") {
      writes.push(request.postDataJSON());
    }
  });
  await openWorkspace(page, password);
  const openCreate = page.getByRole("button", { name: "Create database", includeHidden: true });
  if (!(await openCreate.isVisible())) {
    await page.getByRole("button", { name: "Toggle schema browser" }).click();
  }
  await openCreate.click();
  const dialog = page.getByRole("dialog", { name: "Create database" });
  const field = dialog.getByRole("textbox", { name: "Database name" });
  await expect(dialog).toBeVisible();
  await expect(dialog.locator("form[toolname]")).toHaveAttribute("toolname", createToolName);
  await expect(dialog.locator("form[toolautosubmit]")).toHaveCount(0);
  await expect
    .poll(async () => (await localTools(page)).map(({ name }) => name))
    .toContain(createToolName);

  // Act
  const pending = invokeTool(page, createToolName, { database: name });
  void pending.catch(() => undefined);
  await expect(field).toHaveValue(name);
  expect(writes).toEqual([]);
  let releaseRequest!: () => void;
  const requestReleased = new Promise<void>((resolve) => {
    releaseRequest = resolve;
  });
  await page.route(
    (url) => url.pathname === databasePath,
    async (route) => {
      if (route.request().method() === "POST") await requestReleased;
      await route.continue();
    },
  );
  const created = page.waitForResponse(
    (response) =>
      new URL(response.url()).pathname === databasePath && response.request().method() === "POST",
  );
  try {
    await dialog.getByRole("button", { name: "Create database", exact: true }).click();
    await expect(dialog.getByRole("button", { name: "Creating…" })).toBeDisabled();
    await expect(field).toBeEditable();
  } finally {
    releaseRequest();
  }

  // Assert
  expect((await created).status()).toBe(201);
  expect(await pending).toMatchObject({ database: name });
  expect(writes).toEqual([{ name }]);
  await expect(dialog).not.toBeVisible();
  await expect
    .poll(async () => (await localTools(page)).map(({ name }) => name))
    .not.toContain(createToolName);
}

function isCatalogUrl(url: URL) {
  return url.pathname === catalogPath;
}
