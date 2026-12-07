import { createSPA } from "@askrjs/askr/boot";

import "./shared/monaco-workers";
import { routeRegistry } from "./pages/_routes";

const boot = createSPA({
  root: document.getElementById("app")!,
  registry: routeRegistry,
});

try {
  document.modelContext?.waitForToolsUntil?.(boot);
} catch {
  // Discovery readiness is optional and does not control application startup.
}
