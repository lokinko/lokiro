import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { registerHooks } from "node:module";
import { fileURLToPath, pathToFileURL } from "node:url";

const I18N_STUB_URL =
  "data:text/javascript,export const getCurrentLocale=()=>'en';export const tFor=(_l,_zh,en)=>en;";

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === "../i18n" || specifier.endsWith("/i18n")) {
      return { url: I18N_STUB_URL, shortCircuit: true };
    }
    if ((specifier.startsWith("./") || specifier.startsWith("../")) && !path.extname(specifier) && context.parentURL) {
      const parentDir = path.dirname(fileURLToPath(context.parentURL));
      const candidate = path.resolve(parentDir, `${specifier}.ts`);
      if (fs.existsSync(candidate)) {
        return { url: pathToFileURL(candidate).href, shortCircuit: true };
      }
    }
    return nextResolve(specifier, context);
  },
});

const { ApiError, lokiroApi } = await import("../src/api/client.ts");
const {
  DEFAULT_PROVIDER_PRESETS,
  FALLBACK_ANTIGRAVITY_DEFAULT_MODEL,
  applyAntigravityModelsToPresets,
  buildAntigravityTierGuide,
  getAntigravityDefaultModel,
  isLiveModelCatalogSource,
  mergeProviderPresets,
  normalizeModelOptions,
} = await import("../src/utils/modelPresets.ts");
const {
  ANTIGRAVITY_MODELS_REFRESH_COOLDOWN_MS,
  AntigravityModelsRefreshCoordinator,
  accumulateWsEventRefresh,
  createEmptyPendingWsRefreshBatch,
  fetchAntigravityModelsWithFallback,
} = await import("../src/state/useLokiroStore.ts");

function jsonResponse(body, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

async function withMockFetch(handler, fn) {
  const originalFetch = globalThis.fetch;
  const calls = [];
  globalThis.fetch = async (url, init) => {
    const key = String(url);
    calls.push({ url: key, method: init?.method ?? "GET" });
    return handler(key, init);
  };
  try {
    return await fn(calls);
  } finally {
    globalThis.fetch = originalFetch;
  }
}

test("lokiroApi.listAntigravityModels forwards ?refresh=true only when requested", async () => {
  const samplePayload = {
    available: true,
    source: "antigravity_ls",
    refreshed_at: "2026-12-23T08:00:00Z",
    fingerprint: "fp-live-001",
    default_model: "gemini-5-neon-high",
    default_effort: "high",
    models: ["gemini-5-neon-high", "claude-6-opus"],
    model_options: [
      {
        id: "gemini-5-neon-high",
        label: "Gemini 5 Neon (High)",
        tier: "pro",
        kind: "model",
        default_effort: "high",
        is_default: true,
        source: "antigravity_ls",
      },
      {
        id: "claude-6-opus",
        label: "Claude 6 Opus",
        tier: "pro",
        kind: "model",
        default_effort: "xhigh",
        deprecated: false,
        source: "antigravity_ls",
      },
    ],
    efforts: ["low", "medium", "high", "xhigh"],
    effort_tier_map: { high: "pro", medium: "flash" },
  };

  await withMockFetch(
    async () => jsonResponse(samplePayload),
    async (calls) => {
      const r1 = await lokiroApi.listAntigravityModels();
      await lokiroApi.listAntigravityModels({ refresh: false });
      const r3 = await lokiroApi.listAntigravityModels({ refresh: true });

      assert.deepEqual(
        calls.map((c) => c.url),
        [
          "/api/v1/antigravity/models",
          "/api/v1/antigravity/models",
          "/api/v1/antigravity/models?refresh=true",
        ]
      );
      assert.equal(r1.available, true);
      assert.equal(r1.default_model, "gemini-5-neon-high");
      assert.equal(r3.fingerprint, "fp-live-001");
    }
  );
});

test("mergeProviderPresets and normalizeModelOptions preserve live catalog metadata without injecting stale hardcoded models", () => {
  const liveAntigravityPreset = {
    provider: "antigravity",
    label: "Antigravity (Live)",
    default_transport: "antigravity_conversation",
    supported_transports: ["antigravity_conversation", "mcp_streamable_http"],
    models: ["gemini-5-neon-high", "claude-6-sonnet"],
    model_options: [
      {
        id: "gemini-5-neon-high",
        label: "Gemini 5 Neon (High)",
        description: "Live default model from Antigravity app",
        mapped_tier: "pro",
        kind: "model",
        default_effort: "high",
        is_default: true,
        deprecated: false,
        source: "antigravity_ls",
      },
      {
        id: "claude-6-sonnet",
        label: "Claude 6 Sonnet",
        tier: "pro",
        kind: "model",
        default_effort: "medium",
        deprecated: true,
        source: "antigravity_ls",
      },
    ],
    efforts: ["minimal", "low", "medium", "high", "xhigh"],
    effort_tier_map: { minimal: "flash_lite", low: "flash", high: "pro" },
    default_model: "gemini-5-neon-high",
    default_effort: "high",
    models_source: "antigravity_ls",
    models_refreshed_at: "2026-12-23T08:10:00Z",
    models_fingerprint: "sha256:abc123",
  };

  const merged = mergeProviderPresets([liveAntigravityPreset]);
  const ag = merged.find((p) => p.provider === "antigravity");
  assert.ok(ag, "antigravity preset should exist");

  // Must preserve exact live models and NEVER inject stale hardcoded models
  assert.deepEqual(ag.models, ["gemini-5-neon-high", "claude-6-sonnet"]);
  assert.equal(ag.models.includes(FALLBACK_ANTIGRAVITY_DEFAULT_MODEL), false);
  assert.equal(ag.models_source, "antigravity_ls");
  assert.equal(ag.models_refreshed_at, "2026-12-23T08:10:00Z");
  assert.equal(ag.models_fingerprint, "sha256:abc123");
  assert.deepEqual(ag.effort_tier_map, { minimal: "flash_lite", low: "flash", high: "pro" });

  // Option-level metadata must be preserved through mergeProviderPresets & normalizeModelOptions
  assert.equal(ag.model_options?.length, 2);
  assert.equal(ag.model_options?.[0].tier, "pro");
  assert.equal(ag.model_options?.[0].default_effort, "high");
  assert.equal(ag.model_options?.[0].is_default, true);
  assert.equal(ag.model_options?.[0].deprecated, false);
  assert.equal(ag.model_options?.[0].source, "antigravity_ls");
  assert.equal(ag.model_options?.[1].deprecated, true);
  assert.equal(ag.model_options?.[1].default_effort, "medium");

  const normalized = normalizeModelOptions(ag);
  assert.equal(normalized[0].defaultEffort, "high");
  assert.equal(normalized[0].isDefault, true);
  assert.equal(normalized[0].source, "antigravity_ls");
  assert.equal(normalized[1].deprecated, true);

  // Missing sibling providers should still be populated from defaults
  assert.ok(merged.some((p) => p.provider === "codex"));
  assert.ok(merged.some((p) => p.provider === "gemini"));
});

test("applyAntigravityModelsToPresets updates antigravity cleanly in-place, preserves siblings, and handles fallback responses", () => {
  const initialPresets = mergeProviderPresets(DEFAULT_PROVIDER_PRESETS);
  const codexBefore = initialPresets.find((p) => p.provider === "codex");

  const liveRes = {
    available: true,
    source: "live",
    refreshed_at: "2026-12-23T09:00:00Z",
    fingerprint: "fp-v2",
    default_model: "gemini-5-ultra",
    default_effort: "xhigh",
    models: ["gemini-5-ultra", "gemini-5-flash", "pro"],
    model_options: [
      {
        id: "gemini-5-ultra",
        label: "Gemini 5 Ultra",
        tier: "pro",
        kind: "model",
        default_effort: "xhigh",
        is_default: true,
        source: "live",
      },
      {
        id: "gemini-5-flash",
        label: "Gemini 5 Flash",
        tier: "flash",
        kind: "model",
        default_effort: "medium",
        source: "live",
      },
      {
        id: "pro",
        label: "Pro Tier",
        tier: "pro",
        kind: "tier",
        maps_to: "gemini-5-ultra-tiered",
        source: "live",
      },
    ],
    efforts: ["low", "medium", "high", "xhigh"],
    effort_tier_map: { low: "flash", high: "pro", xhigh: "pro" },
  };

  const updated = applyAntigravityModelsToPresets(initialPresets, liveRes);

  // Immutability & sibling preservation
  assert.notEqual(updated, initialPresets);
  assert.equal(updated.find((p) => p.provider === "codex"), codexBefore);
  assert.equal(
    initialPresets.find((p) => p.provider === "antigravity")?.default_model,
    FALLBACK_ANTIGRAVITY_DEFAULT_MODEL
  );

  const ag = updated.find((p) => p.provider === "antigravity");
  assert.ok(ag);
  assert.deepEqual(ag.models, ["gemini-5-ultra", "gemini-5-flash", "pro"]);
  assert.equal(ag.default_model, "gemini-5-ultra");
  assert.equal(ag.default_effort, "xhigh");
  assert.equal(ag.models_source, "live");
  assert.equal(ag.models_refreshed_at, "2026-12-23T09:00:00Z");
  assert.equal(ag.models_fingerprint, "fp-v2");
  assert.deepEqual(ag.effort_tier_map, { low: "flash", high: "pro", xhigh: "pro" });

  // Dynamic default & tier guide reflect live preset without hardcoded stale default
  assert.equal(getAntigravityDefaultModel(updated), "gemini-5-ultra");
  const guide = buildAntigravityTierGuide(ag);
  assert.equal(guide.defaultModel, "gemini-5-ultra");
  assert.equal(guide.defaultLabel, "Gemini 5 Ultra");
  const proTier = guide.tiers.find((item) => item.tier === "pro");
  assert.equal(proTier?.mapsTo, "gemini-5-ultra-tiered");
  assert.ok(proTier?.effortHintEn.includes("gemini-5-ultra"));

  // Empty unavailable response keeps existing models while recording fallback freshness metadata
  const fallbackRes = {
    available: false,
    source: "static_fallback",
    refreshed_at: "2026-12-23T09:05:00Z",
    default_model: "",
    models: [],
    model_options: [],
    efforts: [],
  };
  const afterFallback = applyAntigravityModelsToPresets(initialPresets, fallbackRes);
  const agFb = afterFallback.find((p) => p.provider === "antigravity");
  assert.ok(agFb);
  assert.equal(agFb.models_source, "static_fallback");
  assert.equal(agFb.models_refreshed_at, "2026-12-23T09:05:00Z");
  assert.ok(agFb.models.length > 0, "should retain fallback models when unavailable response has empty models");

  // Source classifier distinguishes live vs fallback cleanly
  assert.equal(isLiveModelCatalogSource("live"), true);
  assert.equal(isLiveModelCatalogSource("antigravity_ls"), true);
  assert.equal(isLiveModelCatalogSource("cached_live"), true);
  assert.equal(isLiveModelCatalogSource("static_fallback"), false);
  assert.equal(isLiveModelCatalogSource("fallback"), false);
  assert.equal(isLiveModelCatalogSource("default"), false);
  assert.equal(isLiveModelCatalogSource(null), false);
});

test("fetchAntigravityModelsWithFallback degrades gracefully to getConnectorsStatus on 404/405/501 and rethrows 500", async () => {
  for (const status of [404, 405, 501]) {
    await withMockFetch(
      async (url) => {
        if (url.startsWith("/api/v1/antigravity/models")) {
          return jsonResponse({ error: "not found", code: "NOT_FOUND" }, status);
        }
        if (url === "/api/v1/workspaces/ws-42/connectors/status?refresh=true") {
          return jsonResponse({
            mcp_http_url: "http://127.0.0.1:7420/mcp",
            antigravity_configured: true,
            runtimes: [],
            provider_presets: DEFAULT_PROVIDER_PRESETS,
          });
        }
        throw new Error(`unexpected URL: ${url}`);
      },
      async (calls) => {
        const outcome = await fetchAntigravityModelsWithFallback({
          refresh: true,
          workspaceId: "ws-42",
        });
        assert.equal(outcome.source, "connectors_fallback");
        assert.ok(outcome.connectors);
        assert.deepEqual(
          calls.map((c) => c.url),
          [
            "/api/v1/antigravity/models?refresh=true",
            "/api/v1/workspaces/ws-42/connectors/status?refresh=true",
          ]
        );
      }
    );
  }

  // Non-fallback server errors (500) must propagate
  await withMockFetch(
    async () => jsonResponse({ error: "internal failure", code: "INTERNAL_ERROR" }, 500),
    async () => {
      await assert.rejects(
        () => fetchAntigravityModelsWithFallback({ refresh: false, workspaceId: "ws-42" }),
        (err) => err instanceof ApiError && err.status === 500
      );
    }
  );
});

test("AntigravityModelsRefreshCoordinator coalesces single-flight calls, throttles silent triggers for 15s, and honors force:true", async () => {
  let clock = 100_000;
  const coord = new AntigravityModelsRefreshCoordinator({
    cooldownMs: ANTIGRAVITY_MODELS_REFRESH_COOLDOWN_MS,
    now: () => clock,
  });

  const recordedRefreshFlags = [];
  const resolvers = [];
  const executor = (effectiveRefresh) =>
    new Promise((resolve) => {
      recordedRefreshFlags.push(effectiveRefresh);
      resolvers.push(() =>
        resolve({
          source: "endpoint",
          models: {
            available: true,
            source: "live",
            refreshed_at: new Date(clock).toISOString(),
            default_model: "gemini-5-neon-high",
            models: ["gemini-5-neon-high"],
            model_options: [],
            efforts: ["high"],
          },
        })
      );
    });

  // 1. Two concurrent silent calls coalesce into 1 request with effectiveRefresh = false
  const p1 = coord.run({ silent: true }, executor);
  const p2 = coord.run({ silent: true }, executor);
  assert.equal(recordedRefreshFlags.length, 1);
  assert.equal(recordedRefreshFlags[0], false);

  // 2. Two force:true calls arriving while silent call is in-flight queue ONE trailing forced run
  const pForce1 = coord.run({ force: true }, executor);
  const pForce2 = coord.run({ force: true }, executor);
  assert.equal(recordedRefreshFlags.length, 1, "trailing forced run waits for in-flight silent request");

  resolvers[0]();
  const [r1, r2] = await Promise.all([p1, p2]);
  assert.equal(r1.source, "endpoint");
  assert.equal(r2.source, "endpoint");

  await new Promise((r) => setTimeout(r, 0));
  assert.equal(recordedRefreshFlags.length, 2);
  assert.equal(recordedRefreshFlags[1], true, "trailing forced refresh passes effectiveRefresh=true");
  resolvers[1]();
  const [rf1, rf2] = await Promise.all([pForce1, pForce2]);
  assert.equal(rf1.source, "endpoint");
  assert.equal(rf2.source, "endpoint");

  // 3. Silent call within 15s cooldown is skipped
  clock += 5_000;
  const skipped = await coord.run({ silent: true }, executor);
  assert.equal(skipped.skipped, true);
  assert.equal(recordedRefreshFlags.length, 2);

  // 4. force:true bypasses cooldown immediately
  const pForceBypass = coord.run({ silent: true, force: true }, executor);
  assert.equal(recordedRefreshFlags.length, 3);
  assert.equal(recordedRefreshFlags[2], true);
  resolvers[2]();
  const rb = await pForceBypass;
  assert.equal(rb.source, "endpoint");

  // 5. After 15s cooldown elapses, silent trigger executes again
  clock += ANTIGRAVITY_MODELS_REFRESH_COOLDOWN_MS;
  const pAfterCooldown = coord.run({ silent: true }, executor);
  assert.equal(recordedRefreshFlags.length, 4);
  assert.equal(recordedRefreshFlags[3], false);
  resolvers[3]();
  const rac = await pAfterCooldown;
  assert.equal(rac.source, "endpoint");
});

test("accumulateWsEventRefresh marks batch.connectors = true on connectors.models_refreshed", () => {
  const batch = createEmptyPendingWsRefreshBatch();
  const dirty = accumulateWsEventRefresh(
    batch,
    { event_type: "connectors.models_refreshed", run_id: null, payload: { source: "antigravity_ls" } },
    { activeRunId: null, activeTab: "board" }
  );
  assert.equal(dirty, true);
  assert.equal(batch.connectors, true);
  assert.equal(batch.tasks, false);
});

test("regression guard: frontend store and all selection surfaces wire live Antigravity model refresh without hardcoded defaults", () => {
  const webSrc = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../src");
  const read = (rel) => fs.readFileSync(path.join(webSrc, rel), "utf8");

  const storeSrc = read("state/useLokiroStore.ts");
  assert.ok(storeSrc.includes('"connectors.models_refreshed"'), "store must listen for connectors.models_refreshed");
  assert.ok(storeSrc.includes("refreshAntigravityModels"), "store must expose refreshAntigravityModels");
  assert.ok(storeSrc.includes("antigravityModelsRefreshing"), "store must expose antigravityModelsRefreshing");
  assert.ok(storeSrc.includes('addEventListener("focus"'), "store must auto-refresh on window focus");
  assert.ok(storeSrc.includes('addEventListener("visibilitychange"'), "store must auto-refresh on visibilitychange");
  assert.ok(storeSrc.includes("ANTIGRAVITY_MODELS_POLL_INTERVAL_MS"), "store must run periodic visible-tab poll");

  const selectorSrc = read("components/shared/ModelSelector.tsx");
  assert.ok(selectorSrc.includes("onRefreshModels"), "ModelSelector must support onRefreshModels");
  assert.ok(selectorSrc.includes("refreshingModels"), "ModelSelector must support refreshingModels");
  assert.ok(selectorSrc.includes("autoRefreshOnOpen"), "ModelSelector must support autoRefreshOnOpen");
  assert.ok(selectorSrc.includes("RefreshCw"), "ModelSelector must render manual Refresh button");
  assert.ok(selectorSrc.includes("buildAntigravityTierGuide(preset)"), "ModelTierCorrespondenceHint must derive default dynamically from preset");

  const connectorsSrc = read("components/Connectors/ConnectorsView.tsx");
  assert.ok(!connectorsSrc.includes('useState("gemini-pro-orchestrator-neon")'), "ConnectorsView must not hardcode gemini-pro-orchestrator-neon initial state");
  assert.ok(connectorsSrc.includes("autoRefreshOnOpen"), "ConnectorsView must wire autoRefreshOnOpen");
  assert.ok(connectorsSrc.includes("preset={antigravityPreset}"), "ConnectorsView must pass preset to ModelTierCorrespondenceHint");

  const drawerSrc = read("components/BoardAndDag/TaskInspectorDrawer.tsx");
  assert.ok(drawerSrc.includes("autoRefreshOnOpen"), "TaskInspectorDrawer must wire autoRefreshOnOpen");
  assert.ok(drawerSrc.includes("preset={antigravityPreset}"), "TaskInspectorDrawer must pass preset to ModelTierCorrespondenceHint");

  const modalSrc = read("components/BoardAndDag/RunConfirmModal.tsx");
  assert.ok(modalSrc.includes("autoRefreshOnOpen"), "RunConfirmModal must wire autoRefreshOnOpen");
  assert.ok(modalSrc.includes("store.refreshAntigravityModels({ silent: true })"), "RunConfirmModal must silently refresh on open");
  assert.ok(modalSrc.includes("preset={antigravityPreset}"), "RunConfirmModal must pass preset to ModelTierCorrespondenceHint");

  const approvalsSrc = read("components/Approvals/ApprovalsView.tsx");
  assert.ok(!approvalsSrc.includes("antigravity:gemini-pro-orchestrator-neon"), "ApprovalsView must not hardcode stale antigravity summary models");
  assert.ok(approvalsSrc.includes("getAntigravityDefaultModel("), "ApprovalsView must derive default summary model dynamically");
});
