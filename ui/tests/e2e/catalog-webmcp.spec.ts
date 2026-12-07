import { expect, type Page, test } from "@playwright/test";

const catalogToolName = "cassie_get_catalog";
const catalogPath = "/api/v1/admin/catalog";

type BrowserTool = {
  name: string;
  source?: Window | null;
  window?: Window | null;
  annotations?: { readOnlyHint?: boolean };
};

type WebMcpDocument = Document & {
  modelContext?: {
    getTools(): Promise<BrowserTool[]>;
    executeTool(
      tool: BrowserTool,
      input: object,
      options: { signal: AbortSignal },
    ): Promise<string | null>;
  };
};

function localTools(page: Page) {
  return page.evaluate(async () => {
    const modelContext = (document as WebMcpDocument).modelContext;
    if (!modelContext) throw new Error("Expected native WebMCP in Chromium");
    return (await modelContext.getTools())
      .filter((tool) => (tool.source ?? tool.window) === window)
      .map(({ name, annotations }) => ({ name, annotations }));
  });
}

function invokeCatalog(page: Page, input: object) {
  return page.evaluate(
    async ({ input, name }) => {
      const modelContext = (document as WebMcpDocument).modelContext;
      if (!modelContext) throw new Error("Expected native WebMCP in Chromium");
      const tool = (await modelContext.getTools()).find(
        (entry) => entry.name === name && (entry.source ?? entry.window) === window,
      );
      if (!tool) throw new Error("Catalog tool is unavailable");
      const response = await modelContext.executeTool(tool, input, {
        signal: new AbortController().signal,
      });
      return response === null ? null : (JSON.parse(response) as unknown);
    },
    { input, name: catalogToolName },
  );
}

test.use({ launchOptions: { args: ["--enable-features=WebMCP,WebMCPTesting"] } });

test("should_scope_catalog_webmcp_to_the_authenticated_query_workspace", async ({ page }) => {
  // Arrange
  const adminRequests: { path: string; method: string }[] = [];
  page.on("request", (request) => {
    const path = new URL(request.url()).pathname;
    if (path.startsWith("/api/v1/admin/")) adminRequests.push({ path, method: request.method() });
  });
  await page.goto("/");
  await expect(page.getByRole("heading", { name: "Sign in" })).toBeVisible();
  expect(await localTools(page)).toEqual([]);
  await page.getByLabel("Username").fill("root");
  await page.getByLabel("Password").fill("cassie-e2e-password");
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect.poll(() => localTools(page)).toEqual([
    { name: catalogToolName, annotations: expect.objectContaining({ readOnlyHint: true }) },
  ]);

  // Act
  const schema = await invokeCatalog(page, { database: "postgres" });
  const readRequests = adminRequests.filter(({ path }) => path === catalogPath);
  await expect(invokeCatalog(page, { database: " " })).rejects.toThrow();
  await expect(invokeCatalog(page, { database: 17 })).rejects.toThrow();
  await expect(invokeCatalog(page, { database: "postgres", sql: "SELECT 1" })).rejects.toThrow();
  await expect(invokeCatalog(page, { database: "webmcp_missing_database" })).rejects.toThrow();
  expect(adminRequests.filter(({ path }) => path === catalogPath)).toEqual(readRequests);

  const isCatalog = (request: { url(): string }) =>
    new URL(request.url()).pathname === catalogPath;
  await page.route(isCatalogUrl, () => {
    // Leave the catalog request pending until the workspace cancels its fetch.
  });
  const catalogStarted = page.waitForRequest(isCatalog);
  const catalogCanceled = page.waitForEvent("requestfailed", isCatalog);
  const pending = invokeCatalog(page, { database: "postgres" }).then(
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
    databases: [{ id: "postgres", label: "postgres", namespaces: expect.any(Array) }],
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
  expect((await page.request.get(`${catalogPath}?database=postgres`)).status()).toBe(401);
});

function isCatalogUrl(url: URL) {
  return url.pathname === catalogPath;
}
