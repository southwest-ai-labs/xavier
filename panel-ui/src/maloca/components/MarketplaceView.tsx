import React, { useEffect, useState } from "react";
import { InlineAlert } from "../../components/ui/InlineAlert";
import {
  malocaApi,
  MarketListing,
  MarketReceipt,
  MarketConsentRecord,
} from "../api";
import {
  ShoppingBag,
  Tag,
  Shield,
  FileCheck,
  Plus,
  RefreshCw,
  CheckCircle2,
  AlertCircle,
  XCircle,
} from "lucide-react";

export function MarketplaceView() {
  const [subView, setSubView] = useState<"catalogue" | "seller" | "consent">("catalogue");

  // Catalogue State
  const [listings, setListings] = useState<MarketListing[]>([]);
  const [receipts, setReceipts] = useState<MarketReceipt[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [actionMessage, setActionMessage] = useState<string | null>(null);

  // Buy Flow Modal / Status
  const [buyingId, setBuyingId] = useState<string | null>(null);

  // Seller Form State
  const [sellerId, setSellerId] = useState("local-node");
  const [newTitle, setNewTitle] = useState("");
  const [newDesc, setNewDesc] = useState("");
  const [newPrice, setNewPrice] = useState(10);
  const [newLicense, setNewLicense] = useState("cc-by-4.0");
  const [newTermsVersion, setNewTermsVersion] = useState("v1.0");
  const [isPublishing, setIsPublishing] = useState(false);

  // Signing is not available in panel-ui yet (requires client-side ed25519 keypair signing)
  const isSigningAvailable = false;

  // Consent Screen State
  const [consentNodeId, setConsentNodeId] = useState("local-node");
  const [activeConsentNodeId, setActiveConsentNodeId] = useState("local-node");
  const [consentState, setConsentState] = useState<"off" | "local" | "shared" | "shared_sensitive">("off");
  const [consentTermsVer, setConsentTermsVer] = useState("v1.0");
  const [consentVer, setConsentVer] = useState("v1.0");
  const [consentRecords, setConsentRecords] = useState<MarketConsentRecord[]>([]);
  const [isSavingConsent, setIsSavingConsent] = useState(false);

  const fetchMarketData = async (targetNodeId = activeConsentNodeId) => {
    setLoading(true);
    setError(null);
    try {
      const data = await malocaApi.getMarketplaceListings();
      setListings(data);
      // Consent is read for the node on screen only; the API has no unscoped read.
      const consent = await malocaApi.getMarketplaceConsent(targetNodeId);
      setConsentRecords([consent]);
      setConsentState(consent.state);
      setConsentTermsVer(consent.terms_version || "v1.0");
      setConsentVer(consent.consent_version || "v1.0");
      const myReceipts = await malocaApi.getMarketplaceReceipts(targetNodeId).catch(() => []);
      setReceipts(myReceipts);
    } catch (err: unknown) {
      const msg = err instanceof Error ? err.message : "Failed to load marketplace";
      setError(msg);
    } finally {
      setLoading(false);
    }
  };

  // biome-ignore lint/correctness/useExhaustiveDependencies: fetchMarketData reloads when activeConsentNodeId changes
  useEffect(() => {
    void fetchMarketData(activeConsentNodeId);
  }, [activeConsentNodeId]);

  const handleBuy = async (listing: MarketListing) => {
    setBuyingId(listing.id);
    setError(null);
    setActionMessage(null);
    try {
      const receipt = await malocaApi.buyMarketplaceListing({
        listing_id: listing.id,
        buyer_id: activeConsentNodeId,
      });
      setActionMessage(`Purchase successful! Receipt ID: ${receipt.id.slice(0, 8)}... (${receipt.amount_credits} credits)`);
      await fetchMarketData(activeConsentNodeId);
    } catch (err: unknown) {
      const msg = err instanceof Error ? err.message : "Purchase failed";
      setError(msg);
    } finally {
      setBuyingId(null);
    }
  };

  const handleCreateListing = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!isSigningAvailable) {
      setError("Signing required to publish listings.");
      return;
    }
    setIsPublishing(true);
    setError(null);
    setActionMessage(null);
    try {
      const created = await malocaApi.createMarketplaceListing({
        seller_id: sellerId,
        title: newTitle,
        description: newDesc,
        price_credits: Number(newPrice),
        license: newLicense,
        terms_version: newTermsVersion,
      });
      setActionMessage(`Listing created: "${created.title}"`);
      setNewTitle("");
      setNewDesc("");
      await fetchMarketData(activeConsentNodeId);
      setSubView("catalogue");
    } catch (err: unknown) {
      const msg = err instanceof Error ? err.message : "Failed to create listing";
      setError(msg);
    } finally {
      setIsPublishing(false);
    }
  };

  const handleRevokeListing = async (id: string) => {
    if (!isSigningAvailable) {
      setError("Signing required to revoke listings.");
      return;
    }
    if (typeof window !== "undefined" && !window.confirm("Are you sure you want to revoke this listing?")) {
      return;
    }
    setError(null);
    setActionMessage(null);
    try {
      await malocaApi.revokeMarketplaceListing(id);
      setActionMessage(`Listing revoked successfully.`);
      await fetchMarketData(activeConsentNodeId);
    } catch (err: unknown) {
      const msg = err instanceof Error ? err.message : "Failed to revoke listing";
      setError(msg);
    }
  };

  const handleSaveConsent = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!isSigningAvailable) {
      setError("Signing required to update consent.");
      return;
    }
    setIsSavingConsent(true);
    setError(null);
    setActionMessage(null);
    try {
      const updated = await malocaApi.setMarketplaceConsent({
        node_id: consentNodeId,
        state: consentState,
        terms_version: consentTermsVer,
        consent_version: consentVer,
      });
      setActionMessage(`Consent state updated to: ${updated.state.toUpperCase()}`);
      await fetchMarketData();
    } catch (err: unknown) {
      const msg = err instanceof Error ? err.message : "Failed to update consent";
      setError(msg);
    } finally {
      setIsSavingConsent(false);
    }
  };

  return (
    <div className="space-y-6" data-testid="marketplace-view">
      {/* Sub-navigation Controls */}
      <div className="flex flex-col sm:flex-row sm:items-center justify-between gap-4 pb-4 border-b border-[var(--border-subtle)]">
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={() => setSubView("catalogue")}
            className={`px-3 py-1.5 rounded-lg text-xs font-mono transition-colors ${
              subView === "catalogue"
                ? "bg-[color-mix(in_srgb,var(--accent)_20%,transparent)] text-[var(--accent)] border border-[color-mix(in_srgb,var(--accent)_40%,transparent)]"
                : "text-[var(--foreground)] hover:text-[var(--foreground)] hover:bg-white/5"
            }`}
          >
            Buyer Catalogue ({listings.filter((l) => !l.revoked_at_ms).length})
          </button>
          <button
            type="button"
            onClick={() => setSubView("seller")}
            className={`px-3 py-1.5 rounded-lg text-xs font-mono transition-colors ${
              subView === "seller"
                ? "bg-[color-mix(in_srgb,var(--accent)_20%,transparent)] text-[var(--accent)] border border-[color-mix(in_srgb,var(--accent)_40%,transparent)]"
                : "text-[var(--foreground)] hover:text-[var(--foreground)] hover:bg-white/5"
            }`}
          >
            Seller Console
          </button>
          <button
            type="button"
            onClick={() => setSubView("consent")}
            className={`px-3 py-1.5 rounded-lg text-xs font-mono transition-colors ${
              subView === "consent"
                ? "bg-[color-mix(in_srgb,var(--accent)_20%,transparent)] text-[var(--accent)] border border-[color-mix(in_srgb,var(--accent)_40%,transparent)]"
                : "text-[var(--foreground)] hover:text-[var(--foreground)] hover:bg-white/5"
            }`}
          >
            Consent Screen ({consentState.toUpperCase()})
          </button>
        </div>

        <button
          type="button"
          onClick={() => void fetchMarketData()}
          disabled={loading}
          className="flex items-center gap-1.5 text-xs font-mono text-[var(--foreground)] hover:text-[var(--foreground)] transition-colors"
          title="Refresh Data"
        >
          <RefreshCw size={13} className={loading ? "animate-spin" : ""} />
          <span>Sync</span>
        </button>
      </div>

      {/* Action Banners */}
      {actionMessage && (
        <InlineAlert
          variant="status"
          className="p-3 bg-[color-mix(in_srgb,var(--accent)_5%,transparent)] border border-[color-mix(in_srgb,var(--accent)_40%,transparent)] rounded-xl text-[var(--accent)] text-xs font-mono flex items-center gap-2"
        >
          <CheckCircle2
            size={16}
            className="text-[var(--accent)] shrink-0"
            aria-hidden="true"
          />
          <span>{actionMessage}</span>
        </InlineAlert>
      )}

      {error && (
        <InlineAlert
          variant="error"
          className="p-3 bg-rose-950/40 border border-rose-600/40 rounded-xl text-rose-300 text-xs font-mono flex items-center gap-2"
        >
          <AlertCircle
            size={16}
            className="text-rose-400 shrink-0"
            aria-hidden="true"
          />
          <span>{error}</span>
        </InlineAlert>
      )}

      {/* --- SUBVIEW: BUYER CATALOGUE --- */}
      {subView === "catalogue" && (
        <div className="space-y-4">
          <div className="flex items-center justify-between">
            <h2 className="text-sm font-semibold text-[var(--foreground)] uppercase tracking-wider font-mono">
              Available Data Packages
            </h2>
            <span className="text-xs font-mono text-[var(--foreground)]">Settlement: Off-Chain Credits</span>
          </div>

          {loading ? (
            <div className="flex items-center justify-center h-36 text-[var(--foreground)] font-mono text-xs">
              Loading marketplace listings...
            </div>
          ) : listings.length === 0 ? (
            <div className="p-8 text-center border border-dashed border-[var(--border-subtle)] rounded-2xl">
              <ShoppingBag className="w-8 h-8 text-[var(--foreground)] mx-auto mb-2" />
              <p className="text-sm text-[var(--foreground)] font-mono">No listings available in this network yet.</p>
              <button
                type="button"
                onClick={() => setSubView("seller")}
                className="mt-3 px-3 py-1.5 bg-[color-mix(in_srgb,var(--accent)_20%,transparent)] hover:bg-[color-mix(in_srgb,var(--accent)_30%,transparent)] text-[var(--accent)] border border-[color-mix(in_srgb,var(--accent)_40%,transparent)] rounded-lg text-xs font-mono transition-colors"
              >
                Create First Listing
              </button>
            </div>
          ) : (
            <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
              {listings.map((item) => {
                const isRevoked = Boolean(item.revoked_at_ms);
                const hasPurchased = receipts.some((r) => r.listing_id === item.id);

                return (
                  <div
                    key={item.id}
                    className={`glass-panel p-5 rounded-2xl border transition-all ${
                      isRevoked
                        ? "border-rose-900/40 bg-[var(--surface)] opacity-60"
                        : "border-[var(--border-subtle)] bg-[var(--surface)] hover:border-[color-mix(in_srgb,var(--accent)_30%,transparent)]"
                    }`}
                  >
                    <div className="flex items-start justify-between gap-2 mb-2">
                      <h3 className="text-base font-semibold text-[var(--foreground)] tracking-tight">{item.title}</h3>
                      <span
                        className={`text-[11px] font-mono px-2 py-0.5 rounded-full border ${
                          isRevoked
                            ? "border-rose-500/40 text-rose-400 bg-rose-500/10"
                            : "border-[color-mix(in_srgb,var(--accent)_40%,transparent)] text-[var(--accent)] bg-[color-mix(in_srgb,var(--accent)_10%,transparent)] font-bold"
                        }`}
                      >
                        {item.price_credits} CREDITS
                      </span>
                    </div>

                    <p className="text-xs text-[var(--foreground)] mb-4 line-clamp-2">
                      {item.description || "No description provided."}
                    </p>

                    <div className="flex flex-wrap items-center gap-2 text-[10px] font-mono text-[var(--foreground)] mb-4 border-t border-[var(--border-subtle)] pt-3">
                      <span className="flex items-center gap-1">
                        <Tag size={12} className="text-[var(--accent)]" />
                        License: {item.license}
                      </span>
                      <span>·</span>
                      <span>Terms: {item.terms_version}</span>
                      <span>·</span>
                      <span>Seller: {item.seller_id.slice(0, 8)}...</span>
                    </div>

                    <div className="flex items-center justify-between pt-2">
                      {isRevoked ? (
                        <span className="text-xs font-mono text-rose-400 flex items-center gap-1">
                          <XCircle size={14} /> Revoked by seller
                        </span>
                      ) : hasPurchased ? (
                        <span className="text-xs font-mono text-[var(--accent)] flex items-center gap-1">
                          <CheckCircle2 size={14} /> Purchased
                        </span>
                      ) : (
                        <button
                          type="button"
                          onClick={() => void handleBuy(item)}
                          disabled={buyingId === item.id}
                          className="px-4 py-1.5 bg-[color-mix(in_srgb,var(--accent)_20%,transparent)] hover:bg-[color-mix(in_srgb,var(--accent)_30%,transparent)] text-[var(--accent)] border border-[color-mix(in_srgb,var(--accent)_40%,transparent)] rounded-xl text-xs font-mono font-medium transition-all"
                        >
                          {buyingId === item.id ? "Processing..." : `Buy for ${item.price_credits} credits`}
                        </button>
                      )}
                    </div>
                  </div>
                );
              })}
            </div>
          )}

          {receipts.length > 0 && (
            <div className="mt-8 pt-6 border-t border-[var(--border-subtle)]">
              <h3 className="text-xs font-mono text-[var(--foreground)] uppercase tracking-wider mb-3">
                My Purchases & Receipts ({receipts.length})
              </h3>
              <div className="space-y-2">
                {receipts.map((r) => (
                  <div
                    key={r.id}
                    className="p-3 bg-white/5 rounded-xl border border-[var(--border-subtle)] flex items-center justify-between text-xs font-mono"
                  >
                    <div>
                      <span className="text-[var(--foreground)] font-bold">Listing ID:</span> {r.listing_id}
                      <span className="text-[var(--foreground)] ml-2">Receipt: {r.id.slice(0, 8)}...</span>
                    </div>
                    <span className="text-[var(--accent)] font-bold">{r.amount_credits} CREDITS</span>
                  </div>
                ))}
              </div>
            </div>
          )}
        </div>
      )}

      {/* --- SUBVIEW: SELLER CONSOLE --- */}
      {subView === "seller" && (
        <div className="space-y-6">
          <div className="glass-panel p-6 rounded-2xl border border-[var(--border-subtle)] bg-[var(--surface)]">
            <h2 className="text-base font-semibold text-[var(--foreground)] mb-1">Publish New Dataset / Package</h2>
            <p className="text-xs text-[var(--foreground)] mb-6 font-mono">
              Listings are recorded on SQLite v2 and broadcast to authorized mesh buyers.
            </p>

            <form onSubmit={handleCreateListing} className="space-y-4 max-w-xl">
              <div>
                <label htmlFor="marketplace-seller-id" className="block text-xs font-mono text-[var(--foreground)] mb-1">Seller Identity / Node ID</label>
                <input
                  id="marketplace-seller-id"
                  type="text"
                  required
                  value={sellerId}
                  onChange={(e) => setSellerId(e.target.value)}
                  className="w-full bg-[var(--surface)] border border-[var(--border-subtle)] rounded-xl px-3 py-2 text-xs font-mono text-[var(--foreground)] focus:outline-none focus:border-[var(--border-focus)]"
                />
              </div>

              <div>
                <label htmlFor="marketplace-listing-title" className="block text-xs font-mono text-[var(--foreground)] mb-1">Listing Title</label>
                <input
                  id="marketplace-listing-title"
                  type="text"
                  required
                  placeholder="e.g. Colombian Biology QA Dataset (ICFES High Quality)"
                  value={newTitle}
                  onChange={(e) => setNewTitle(e.target.value)}
                  className="w-full bg-[var(--surface)] border border-[var(--border-subtle)] rounded-xl px-3 py-2 text-xs font-mono text-[var(--foreground)] focus:outline-none focus:border-[var(--border-focus)]"
                />
              </div>

              <div>
                <label htmlFor="marketplace-listing-desc" className="block text-xs font-mono text-[var(--foreground)] mb-1">Description</label>
                <textarea
                  id="marketplace-listing-desc"
                  rows={3}
                  placeholder="Package contents, schema information, provenance details..."
                  value={newDesc}
                  onChange={(e) => setNewDesc(e.target.value)}
                  className="w-full bg-[var(--surface)] border border-[var(--border-subtle)] rounded-xl px-3 py-2 text-xs font-mono text-[var(--foreground)] focus:outline-none focus:border-[var(--border-focus)] resize-none"
                />
              </div>

              <div className="grid grid-cols-1 sm:grid-cols-3 gap-3">
                <div>
                  <label htmlFor="marketplace-listing-price" className="block text-xs font-mono text-[var(--foreground)] mb-1">Price (Credits)</label>
                  <input
                    id="marketplace-listing-price"
                    type="number"
                    min={0}
                    required
                    value={newPrice}
                    onChange={(e) => setNewPrice(Number(e.target.value))}
                    className="w-full bg-[var(--surface)] border border-[var(--border-subtle)] rounded-xl px-3 py-2 text-xs font-mono text-[var(--foreground)] focus:outline-none focus:border-[var(--border-focus)]"
                  />
                </div>

                <div>
                  <label htmlFor="marketplace-listing-license" className="block text-xs font-mono text-[var(--foreground)] mb-1">License</label>
                  <select
                    id="marketplace-listing-license"
                    value={newLicense}
                    onChange={(e) => setNewLicense(e.target.value)}
                    className="w-full bg-[var(--surface)] border border-[var(--border-subtle)] rounded-xl px-3 py-2 text-xs font-mono text-[var(--foreground)] focus:outline-none focus:border-[var(--border-focus)]"
                  >
                    <option value="cc-by-4.0">cc-by-4.0</option>
                    <option value="cc0-1.0">cc0-1.0</option>
                    <option value="mit">mit</option>
                    <option value="apache-2.0">apache-2.0</option>
                    <option value="proprietary-research">proprietary-research</option>
                  </select>
                </div>

                <div>
                  <label htmlFor="marketplace-listing-terms-version" className="block text-xs font-mono text-[var(--foreground)] mb-1">Terms Version</label>
                  <input
                    id="marketplace-listing-terms-version"
                    type="text"
                    value={newTermsVersion}
                    onChange={(e) => setNewTermsVersion(e.target.value)}
                    className="w-full bg-[var(--surface)] border border-[var(--border-subtle)] rounded-xl px-3 py-2 text-xs font-mono text-[var(--foreground)] focus:outline-none focus:border-[var(--border-focus)]"
                  />
                </div>
              </div>

              <div className="flex items-center gap-3 mt-2">
                <button
                  type="submit"
                  disabled={isPublishing || !isSigningAvailable}
                  className={`flex items-center gap-2 px-5 py-2.5 font-semibold rounded-xl text-xs font-mono transition-all ${
                    !isSigningAvailable
                      ? "bg-white/10 text-[var(--foreground)] cursor-not-allowed border border-[var(--border-subtle)]"
                      : "bg-[var(--accent)] text-[var(--accent-foreground)] hover:bg-[var(--accent)] shadow-[0_0_15px_color-mix(in_srgb,var(--accent)_30%,transparent)]"
                  }`}
                  title={!isSigningAvailable ? "Signing required (ed25519 publisher signature)" : undefined}
                >
                  <Plus size={16} />
                  {isPublishing ? "Publishing..." : "Publish Listing"}
                </button>
                {!isSigningAvailable && (
                  <span className="text-[11px] font-mono text-amber-400/80 bg-amber-500/10 px-2.5 py-1 rounded-lg border border-amber-500/20">
                    Signing required (client-side Ed25519 signature)
                  </span>
                )}
              </div>
            </form>
          </div>

          {/* Manage Published Listings */}
          <div>
            <h3 className="text-xs font-mono text-[var(--foreground)] uppercase tracking-wider mb-3">
              Published Listings Management
            </h3>
            <div className="space-y-2">
              {listings.map((l) => (
                <div
                  key={l.id}
                  className="p-3 bg-[var(--surface)] rounded-xl border border-[var(--border-subtle)] flex items-center justify-between text-xs font-mono"
                >
                  <div>
                    <span className="text-[var(--foreground)] font-semibold">{l.title}</span>
                    <span className="text-[var(--foreground)] ml-2 font-mono text-[11px]">{l.id}</span>
                  </div>
                  <div className="flex items-center gap-3">
                    <span className="text-[var(--accent)] font-bold">{l.price_credits} credits</span>
                    {!l.revoked_at_ms ? (
                      <button
                        type="button"
                        disabled={!isSigningAvailable}
                        onClick={() => void handleRevokeListing(l.id)}
                        className={`px-2.5 py-1 rounded-lg text-[11px] transition-colors ${
                          !isSigningAvailable
                            ? "bg-white/5 text-[var(--foreground)] border border-[var(--border-subtle)] cursor-not-allowed"
                            : "bg-rose-500/10 hover:bg-rose-500/20 text-rose-400 border border-rose-500/30"
                        }`}
                        title={!isSigningAvailable ? "Signing required to revoke" : undefined}
                      >
                        Revoke
                      </button>
                    ) : (
                      <span className="text-rose-400 text-[11px]">Revoked</span>
                    )}
                  </div>
                </div>
              ))}
            </div>
          </div>
        </div>
      )}

      {/* --- SUBVIEW: CONSENT SCREEN --- */}
      {subView === "consent" && (
        <div className="space-y-6">
          <div className="glass-panel p-6 rounded-2xl border border-[var(--border-subtle)] bg-[var(--surface)]">
            <div className="flex items-center gap-2 mb-2">
              <Shield className="w-5 h-5 text-[var(--accent)]" />
              <h2 className="text-base font-semibold text-[var(--foreground)]">Data Node Participation Consent</h2>
            </div>
            <p className="text-xs text-[var(--foreground)] mb-6 font-mono leading-relaxed">
              Define the boundary for telemetry, dataset sharing and P2P exchange for this node.
              State changes require affirmative terms and version acknowledgment.
            </p>

            <form onSubmit={handleSaveConsent} className="space-y-5 max-w-xl">
              <div>
                <label htmlFor="marketplace-consent-node-id" className="block text-xs font-mono text-[var(--foreground)] mb-1">Target Node ID</label>
                <div className="flex gap-2">
                  <input
                    id="marketplace-consent-node-id"
                    type="text"
                    required
                    value={consentNodeId}
                    onChange={(e) => setConsentNodeId(e.target.value)}
                    onBlur={() => setActiveConsentNodeId(consentNodeId.trim())}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") {
                        e.preventDefault();
                        if (e.nativeEvent.isComposing || e.keyCode === 229) return;
                        setActiveConsentNodeId(consentNodeId.trim());
                      }
                    }}
                    className="flex-1 bg-[var(--surface)] border border-[var(--border-subtle)] rounded-xl px-3 py-2 text-xs font-mono text-[var(--foreground)] focus:outline-none focus:border-[var(--border-focus)]"
                  />
                  <button
                    type="button"
                    onClick={() => setActiveConsentNodeId(consentNodeId.trim())}
                    className="px-3 py-2 bg-white/10 hover:bg-white/20 text-[var(--foreground)] rounded-xl text-xs font-mono transition-colors"
                  >
                    Load Node
                  </button>
                </div>
              </div>

              <div>
                <span className="block text-xs font-mono text-[var(--foreground)] mb-2">Consent Tier</span>
                <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
                  {[
                    { id: "off", label: "Off", desc: "No telemetry or data leaves node." },
                    { id: "local", label: "Local Only", desc: "Collected locally, never leaves node." },
                    { id: "shared", label: "Shared", desc: "Sanitized data may leave node for consensus." },
                    { id: "shared_sensitive", label: "Shared Sensitive", desc: "Full mesh data collaboration." },
                  ].map((tier) => (
                    <button
                      key={tier.id}
                      type="button"
                      onClick={() => setConsentState(tier.id as any)}
                      className={`p-3 rounded-xl border text-left transition-all ${
                        consentState === tier.id
                          ? "border-[color-mix(in_srgb,var(--accent)_60%,transparent)] bg-[color-mix(in_srgb,var(--accent)_10%,transparent)] text-[var(--foreground)] shadow-[inset_0_0_8px_color-mix(in_srgb,var(--accent)_10%,transparent)]"
                          : "border-[var(--border-subtle)] bg-[var(--surface)] text-[var(--foreground)] hover:border-[var(--border-subtle)]"
                      }`}
                    >
                      <div className="font-mono text-xs font-bold capitalize text-[var(--foreground)] mb-0.5">
                        {tier.label}
                      </div>
                      <div className="text-[10px] text-[var(--foreground)] leading-tight">{tier.desc}</div>
                    </button>
                  ))}
                </div>
              </div>

              <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
                <div>
                  <label htmlFor="marketplace-consent-terms-version" className="block text-xs font-mono text-[var(--foreground)] mb-1">Terms Version</label>
                  <input
                    id="marketplace-consent-terms-version"
                    type="text"
                    required
                    aria-label="Terms Version"
                    value={consentTermsVer}
                    onChange={(e) => setConsentTermsVer(e.target.value)}
                    className="w-full bg-[var(--surface)] border border-[var(--border-subtle)] rounded-xl px-3 py-2 text-xs font-mono text-[var(--foreground)] focus:outline-none focus:border-[var(--border-focus)]"
                  />
                </div>

                <div>
                  <label htmlFor="marketplace-consent-version" className="block text-xs font-mono text-[var(--foreground)] mb-1">Consent Version</label>
                  <input
                    id="marketplace-consent-version"
                    type="text"
                    required
                    aria-label="Consent Version"
                    value={consentVer}
                    onChange={(e) => setConsentVer(e.target.value)}
                    className="w-full bg-[var(--surface)] border border-[var(--border-subtle)] rounded-xl px-3 py-2 text-xs font-mono text-[var(--foreground)] focus:outline-none focus:border-[var(--border-focus)]"
                  />
                </div>
              </div>

              <div className="flex items-center gap-3">
                <button
                  type="submit"
                  disabled={isSavingConsent || !isSigningAvailable}
                  className={`flex items-center gap-2 px-5 py-2.5 font-semibold rounded-xl text-xs font-mono transition-all ${
                    !isSigningAvailable
                      ? "bg-white/10 text-[var(--foreground)] cursor-not-allowed border border-[var(--border-subtle)]"
                      : "bg-[var(--accent)] text-[var(--accent-foreground)] hover:bg-[var(--accent)] shadow-[0_0_15px_color-mix(in_srgb,var(--accent)_30%,transparent)]"
                  }`}
                  title={!isSigningAvailable ? "Signing required (ed25519 node signature)" : undefined}
                >
                  <FileCheck size={16} />
                  {isSavingConsent ? "Saving..." : "Apply Node Consent"}
                </button>
                {!isSigningAvailable && (
                  <span className="text-[11px] font-mono text-amber-400/80 bg-amber-500/10 px-2.5 py-1 rounded-lg border border-amber-500/20">
                    Signing required (client-side Ed25519 signature)
                  </span>
                )}
              </div>
            </form>
          </div>

          {/* Historical / Active Node Consents */}
          <div>
            <h3 className="text-xs font-mono text-[var(--foreground)] uppercase tracking-wider mb-3">
              Recorded Node Consents
            </h3>
            <div className="space-y-2">
              {consentRecords.map((c) => (
                <div
                  key={c.node_id}
                  className="p-3 bg-[var(--surface)] rounded-xl border border-[var(--border-subtle)] flex items-center justify-between text-xs font-mono"
                >
                  <div className="flex items-center gap-2">
                    <span className="text-[var(--foreground)] font-semibold">{c.node_id}</span>
                    <span className="text-[var(--foreground)] text-[11px]">Terms: {c.terms_version}</span>
                  </div>
                  <span
                    className={`px-2 py-0.5 rounded-full text-[10px] font-bold uppercase border ${
                      c.state === "off"
                        ? "border-rose-500/30 text-rose-400 bg-rose-500/10"
                        : "border-[color-mix(in_srgb,var(--accent)_30%,transparent)] text-[var(--accent)] bg-[color-mix(in_srgb,var(--accent)_10%,transparent)]"
                    }`}
                  >
                    {c.state}
                  </span>
                </div>
              ))}
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
export default MarketplaceView;
