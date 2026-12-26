#!/usr/bin/env node
/**
 * Theme Token Lint Guard
 *
 * Enforces that migrated UI surfaces in `panel-ui/src/` use semantic CSS
 * variables instead of hardcoded `#39ff14` neon-green values or hardcoded dark
 * backgrounds (`bg-[#050505]`, `bg-[#0a0a0a]`, `bg-black`, etc.).
 *
 * Allowed exceptions:
 *  - `src/lib/theme/tokens.ts` (canonical theme token definitions)
 *  - `.cyberpunk` CSS rule blocks inside `src/index.css`
 *  - Explicit baseline list of unmigrated secondary feature components below
 *    (remove entries as components are migrated to semantic tokens).
 */

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const PANEL_UI_ROOT = path.resolve(__dirname, "..");
const SRC_DIR = path.join(PANEL_UI_ROOT, "src");

const ALLOWED_FILES = new Set(["src/lib/theme/tokens.ts"]);

/**
 * Unmigrated secondary feature components tracked as a baseline ignore list.
 * Do NOT add newly migrated core components here; remove entries as files are
 * migrated to semantic CSS variables.
 */
const BASELINE_IGNORE_FILES = new Set([
  "src/App.tsx",
  "src/auth/BackupCodesPage.tsx",
  "src/auth/MasterKeyPage.tsx",
  "src/auth/RecoveryPage.tsx",
  "src/auth/RegisterPage.tsx",
  "src/auth/TwoFactorSetup.tsx",
  "src/components/AgentsView.tsx",
  "src/components/ApiKeyInput.tsx",
  "src/components/BookmarkItem.tsx",
  "src/components/BookmarksView.tsx",
  "src/components/Brain2/Brain2VramDashboard.tsx",
  "src/components/CliAgentList.tsx",
  "src/components/CloudRelayConfig.tsx",
  "src/components/CloudSyncCard.tsx",
  "src/components/ColabAuthButton.tsx",
  "src/components/ConfigModal.tsx",
  "src/components/DataCommonsConfigUI.tsx",
  "src/components/DataNodeDashboard.tsx",
  "src/components/DraggableWidget.tsx",
  "src/components/ErrorBoundary.tsx",
  "src/components/FounderNodeStatusCard.tsx",
  "src/components/GraphCanvas.tsx",
  "src/components/GraphView.tsx",
  "src/components/HeadlessToggle.tsx",
  "src/components/LeaseCard.tsx",
  "src/components/MemoryBrowser.tsx",
  "src/components/MemoryDetailModal.tsx",
  "src/components/Mesh/CreateNetworkWizard.tsx",
  "src/components/Mesh/DaoGovernancePanel.tsx",
  "src/components/Mesh/FamilyHealthRecords.tsx",
  "src/components/Mesh/MeshChatView.tsx",
  "src/components/Mesh/MeshHubView.tsx",
  "src/components/Mesh/MeshTopologyGraph.tsx",
  "src/components/Mesh/VoiceCallModal.tsx",
  "src/components/MeshConfig.tsx",
  "src/components/MessagingConfigModal.tsx",
  "src/components/OfflineModelManager.tsx",
  "src/components/OllamaModelManager.tsx",
  "src/components/Onboarding/FirstLoginSecurityOnboarding.tsx",
  "src/components/Onboarding/HardwareStep.tsx",
  "src/components/Onboarding/IntegrationsStep.tsx",
  "src/components/Onboarding/OnboardingFlow.tsx",
  "src/components/Onboarding/SystemScanStep.tsx",
  "src/components/OpenUi/Accordion.tsx",
  "src/components/OpenUi/Card.tsx",
  "src/components/OpenUi/ListBlock.tsx",
  "src/components/OpenUi/RenderSurface.tsx",
  "src/components/OpenUi/SectionBlock.tsx",
  "src/components/OpenUi/SpecialCards.tsx",
  "src/components/OpenUi/TextCallout.tsx",
  "src/components/OperationModeBadge.tsx",
  "src/components/ProviderSelector.tsx",
  "src/components/PureRag/PureRagDetailCard.tsx",
  "src/components/PureRag/PureRagResultsList.tsx",
  "src/components/PureRag/PureRagTopSearchBar.tsx",
  "src/components/PureRag/PureRagView.tsx",
  "src/components/QuotaTable.tsx",
  "src/components/ResponsiveDrawer.tsx",
  "src/components/SeedPhraseDisplay.tsx",
  "src/components/SystemAlertBanner.tsx",
  "src/components/Telecom/AgentResponderSelect.tsx",
  "src/components/Telecom/ClearanceBadge.tsx",
  "src/components/Telecom/DirectChatView.tsx",
  "src/components/Telecom/FileSandboxModal.tsx",
  "src/components/Telecom/PeerDiscoveryCard.tsx",
  "src/components/Telecom/ShareContextModal.tsx",
  "src/components/Telecom/TelecomAuditTrailView.tsx",
  "src/components/Telecom/TelecomHubView.tsx",
  "src/components/Telecom/VoiceNotePlayer.tsx",
  "src/components/ThemeToggle.tsx",
  "src/components/UsageMetricsPanel.tsx",
  "src/components/WalletView.tsx",
  "src/components/WorkspaceSelector.tsx",
  "src/components/XavierLandingView.tsx",
  "src/components/modals/FeedbackModal.tsx",
  "src/components/modals/NodeConnectionModal.tsx",
  "src/components/modals/ShortcutsModal.tsx",
  "src/components/ui/ErrorToast.tsx",
  "src/components/ui/SegmentedControl.tsx",
  "src/components/ui/ThemedButton.tsx",
  "src/features/training-studio/TrainingStudioView.tsx",
  "src/pages/Overview.tsx",
  "src/pages/Settings/LeaseHistoryPage.tsx",
  "src/pages/Settings/LeasesPage.tsx",
  "src/pages/Settings/Providers.tsx",
  "src/pages/Settings/Security.tsx",
]);

const TSX_RULES = [
  {
    name: "raw-neon-green",
    regex: /#39ff14\b/gi,
    message: "Use var(--accent) / semantic theme tokens instead of raw #39ff14",
  },
  {
    name: "hardcoded-dark-bg",
    regex: /\bbg-\[#(?:0[0-9a-f]{5}|1[0-9a-f]{5}|000000|000)\](?:\/\d+)?|\bbg-black(?:\/\d+)?(?![\w-])/gi,
    message:
      "Use semantic surface tokens (bg-[var(--background)], bg-[var(--surface)], bg-[var(--surface-card)]) instead of hardcoded dark backgrounds",
  },
];

const CSS_RULES = [
  {
    name: "raw-neon-green",
    regex: /#39ff14\b/gi,
    message: "Raw #39ff14 is only permitted inside .cyberpunk rules in src/index.css",
  },
  {
    name: "hardcoded-dark-hex",
    regex: /#(?:050505|0a0a0a|1a1a1a)\b/gi,
    message: "Hardcoded dark hex backgrounds are only permitted inside .cyberpunk rules in src/index.css",
  },
];

function walkFiles(dir) {
  const results = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const fullPath = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      results.push(...walkFiles(fullPath));
    } else if (/\.(ts|tsx|css)$/.test(entry.name)) {
      results.push(fullPath);
    }
  }
  return results;
}

export function scanFileContent(relPath, content) {
  const normalized = relPath.replace(/\\/g, "/");
  if (ALLOWED_FILES.has(normalized) || BASELINE_IGNORE_FILES.has(normalized)) {
    return [];
  }

  const violations = [];
  const lines = content.split(/\r?\n/);
  const isIndexCss = normalized === "src/index.css";
  const rules = normalized.endsWith(".css") ? CSS_RULES : TSX_RULES;

  // Track .cyberpunk { ... } brace depth in src/index.css
  let inCyberpunkBlock = false;
  let cyberpunkDepth = 0;

  for (let idx = 0; idx < lines.length; idx++) {
    const line = lines[idx];

    if (isIndexCss) {
      if (!inCyberpunkBlock && /^\s*\.cyberpunk\b/.test(line)) {
        inCyberpunkBlock = true;
        cyberpunkDepth = 0;
      }
      if (inCyberpunkBlock) {
        const opens = (line.match(/\{/g) || []).length;
        const closes = (line.match(/\}/g) || []).length;
        cyberpunkDepth += opens - closes;
        if (cyberpunkDepth <= 0 && closes > 0) {
          inCyberpunkBlock = false;
          cyberpunkDepth = 0;
        }
        continue;
      }
    }

    for (const rule of rules) {
      rule.regex.lastIndex = 0;
      let match;
      while ((match = rule.regex.exec(line)) !== null) {
        violations.push({
          file: normalized,
          line: idx + 1,
          rule: rule.name,
          match: match[0],
          message: rule.message,
        });
      }
    }
  }

  return violations;
}

function main() {
  const files = walkFiles(SRC_DIR).sort();
  const allViolations = [];

  for (const absPath of files) {
    const relPath = path.relative(PANEL_UI_ROOT, absPath).replace(/\\/g, "/");
    const content = fs.readFileSync(absPath, "utf8");
    allViolations.push(...scanFileContent(relPath, content));
  }

  if (allViolations.length > 0) {
    console.error(
      `\nTheme token lint guard failed with ${allViolations.length} violation(s):\n`,
    );
    for (const v of allViolations) {
      console.error(`  ${v.file}:${v.line} [${v.rule}] "${v.match}" — ${v.message}`);
    }
    console.error("");
    process.exit(1);
  }

  console.log(
    `Theme token lint guard passed (${files.length} files scanned, ${BASELINE_IGNORE_FILES.size} legacy baseline files ignored).`,
  );
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main();
}
