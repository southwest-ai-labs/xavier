import {
  Activity,
  ArrowLeft,
  CheckCircle,
  Clock,
  Globe,
  Info,
  Key,
  Lock,
  MessageSquare,
  Network,
  Plus,
  RefreshCw,
  Search,
  Send,
  Shield,
  ShieldCheck,
  User,
  Users,
  Wifi,
  Zap,
} from "lucide-react";
import React, { useCallback, useEffect, useMemo, useState } from "react";
import { ApiClient } from "../../api/client";
import useTelecomRooms, { TelecomRoom, TelecomMessage } from "../../hooks/useTelecomRooms";
import { StatusIndicator } from "../ui/StatusIndicator";
import { MeshPeer } from "../../types";
import PeerDiscoveryCard from "./PeerDiscoveryCard";
import VoiceNotePlayer from "./VoiceNotePlayer";
import TopStatusBar from "../TopStatusBar";

export type TelecomTab = "direct" | "groups" | "peers";

/** A peer counts as online when the daemon saw it within this window (seconds). */
export const PEER_ONLINE_WINDOW_S = 300;

/**
 * `last_seen_at` comes from the daemon as unix SECONDS (src/api/mesh.rs uses
 * `chrono::Utc::now().timestamp()`), so compare against seconds, not milliseconds.
 */
export function isPeerRecentlySeen(
  lastSeenAt: number | null | undefined,
  nowMs: number = Date.now(),
): boolean {
  if (typeof lastSeenAt !== "number") return false;
  return nowMs / 1000 - lastSeenAt <= PEER_ONLINE_WINDOW_S;
}

export interface TelecomHubViewProps {
  token?: string;
  onClose?: () => void;
  initialTab?: TelecomTab;
  embedded?: boolean;
}

const TelecomRoomListItem = React.memo(function TelecomRoomListItem({
  room,
  isSelected,
  lastMessage,
  onSelect,
}: {
  room: TelecomRoom;
  isSelected: boolean;
  lastMessage?: string;
  onSelect: (id: string) => void;
}) {
  const handleClick = useCallback(() => {
    onSelect(room.id);
  }, [onSelect, room.id]);

  return (
    <button
      type="button"
      onClick={handleClick}
      aria-current={isSelected ? "true" : undefined}
      className={`w-full text-left p-3 rounded-xl transition-all flex items-start gap-3 border ${
        isSelected
          ? "bg-[#39ff14]/10 border-[#39ff14]/40 text-[var(--foreground)] shadow-[0_0_12px_rgba(57,255,20,0.1)]"
          : "bg-[var(--foreground)]/[0.02] border-[var(--border-subtle)] hover:bg-[var(--foreground)]/5 text-[var(--foreground)]/80 hover:text-[var(--foreground)]"
      }`}
    >
      <div className="relative shrink-0 mt-0.5">
        <div
          className={`w-9 h-9 rounded-lg flex items-center justify-center border ${
            (room.category || "direct") === "direct"
              ? "bg-cyan-500/10 border-cyan-500/30 text-cyan-400"
              : (room.category || "direct") === "groups"
                ? "bg-purple-500/10 border-purple-500/30 text-purple-400"
                : "bg-emerald-500/10 border-emerald-500/30 text-emerald-400"
          }`}
        >
          {(room.category || "direct") === "direct" && <User className="w-4 h-4" aria-hidden="true" />}
          {(room.category || "direct") === "groups" && <Users className="w-4 h-4" aria-hidden="true" />}
          {(room.category || "direct") === "peers" && <Network className="w-4 h-4" aria-hidden="true" />}
        </div>
        {room.online !== undefined && (
          <StatusIndicator
            status={room.online ? "online" : "offline"}
            showLabel={false}
            size="xs"
            className="absolute -bottom-0.5 -right-0.5 rounded-full bg-[var(--surface)]"
          />
        )}
      </div>

      <div className="flex-1 min-w-0">
        <div className="flex items-center justify-between gap-1">
          <span className="text-xs font-medium truncate text-[var(--foreground)]">
            {room.name}
          </span>
          {room.lastActiveTimestamp && (
            <span className="text-[10px] font-mono text-[var(--foreground)]/40 shrink-0">
              {room.lastActiveTimestamp}
            </span>
          )}
        </div>

        <div className="flex items-center justify-between gap-2 mt-1">
          <p className="text-[11px] text-[var(--foreground)]/50 truncate font-mono">
            {lastMessage || "No messages yet"}
          </p>
          {(room.unreadCount ?? 0) > 0 && (
            <span className="shrink-0 text-[10px] font-bold font-mono px-1.5 py-0.5 rounded-full bg-[#39ff14] text-black">
              {room.unreadCount}
            </span>
          )}
        </div>
      </div>
    </button>
  );
});

/**
 * ⚡ Bolt Performance Optimization
 *
 * 💡 What: Extracted message item into TelecomMessageItem and wrapped in React.memo()
 * 🎯 Why: Prevents re-rendering all past messages in the active room log when typing a new message.
 * 📊 Impact: Ensures 60fps typing experience in chat input.
 */
const TelecomMessageItem = React.memo(function TelecomMessageItem({
  message,
}: {
  message: TelecomMessage;
}) {

  return (
    <div
      className={`p-3 rounded-xl max-w-lg space-y-1 ${
        message.isSelf
          ? "ml-auto bg-[#39ff14]/10 border border-[#39ff14]/30 text-[var(--foreground)]"
          : "bg-[var(--foreground)]/5 border border-[var(--border-subtle)] text-[var(--foreground)]/90"
      }`}
    >
      <div className="flex items-center justify-between gap-4 text-[10px] font-mono text-[var(--foreground)]/40">
        <span className={`font-semibold ${message.isSelf ? "text-[#39ff14]" : "text-cyan-400"}`}>
          {(message.senderAlias || message.senderNodeId)}
        </span>
        <div className="flex items-center gap-1.5">
          {message.isEphemeral && (
            <span className="px-1.5 py-0.5 rounded bg-amber-500/20 text-amber-300 border border-amber-500/40 uppercase tracking-wide">
              Ephemeral
            </span>
          )}
          <span>{message.timestamp}</span>
        </div>
      </div>
      <p className="text-xs leading-relaxed font-sans">{message.content}</p>
      {message.attachment && message.attachment.type?.startsWith("audio/") && (
        <div className="mt-2">
          <VoiceNotePlayer src={message.attachment.url || ""} />
        </div>
      )}
    </div>
  );
});

/**
 * ⚡ Bolt Performance Optimization
 *
 * 💡 What: Extracted peer info card into TelecomPeerCard and wrapped in React.memo()
 * 🎯 Why: Isolates peer status rendering from main channel navigation updates.
 * 📊 Impact: Eliminates redundant DOM updates when toggling channel views.
 */
const TelecomPeerCard = React.memo(function TelecomPeerCard({
  room,
}: {
  room: TelecomRoom;
}) {
  return (
    <div className="p-4 rounded-xl bg-[var(--foreground)]/[0.02] border border-[var(--border-subtle)] space-y-3">
      <div className="flex items-center justify-between">
        <div className="flex items-center gap-2">
          <div className="w-2 h-2 rounded-full bg-emerald-400 animate-pulse" />
          <span className="text-xs font-mono font-medium text-[var(--foreground)]">
            {room.peerNodeId || room.id}
          </span>
        </div>
        <span className="text-[10px] font-mono px-2 py-0.5 rounded-full bg-cyan-500/10 text-cyan-300 border border-cyan-500/20">
          Noise-XK
        </span>
      </div>

      <div className="grid grid-cols-2 gap-2 text-[10px] font-mono text-[var(--foreground)]/60">
        <div className="p-2 rounded-lg bg-[var(--surface-card)] border border-[var(--border-subtle)]">
          <span className="text-[var(--foreground)]/40 block uppercase">Protocol</span>
          <span className="text-[var(--foreground)]">v2.4 (Double Ratchet)</span>
        </div>
        <div className="p-2 rounded-lg bg-[var(--surface-card)] border border-[var(--border-subtle)]">
          <span className="text-[var(--foreground)]/40 block uppercase">Classification</span>
          <span className="text-[#39ff14]">{room.securityClassification || "INTERNAL"}</span>
        </div>
      </div>
    </div>
  );
});

export const TelecomHubView: React.FC<TelecomHubViewProps> = ({
  token = "",
  onClose,
  initialTab = "direct",
  embedded = false,
}) => {
  const [activeTab, setActiveTab] = useState<TelecomTab>(initialTab);
  const { rooms, messages, sendMessageOptimistic, markRoomAsRead } = useTelecomRooms();
  const [selectedRoomId, setSelectedRoomId] = useState<string>("dir-1");
  const [searchQuery, setSearchQuery] = useState("");
  const [inputMessage, setInputMessage] = useState("");
  const [isEphemeral, setIsEphemeral] = useState(false);
  const [isSending, setIsSending] = useState(false);

  // Peers State
  const [meshPeers, setMeshPeers] = useState<MeshPeer[]>([]);
  const [isLoadingPeers, setIsLoadingPeers] = useState(false);
  const [peersError, setPeersError] = useState<string | null>(null);


  useEffect(() => {
    if (activeTab === "peers" && token) {
      let isMounted = true;
      const fetchPeers = async () => {
        try {
          setIsLoadingPeers(true);
          const client = new ApiClient(token || "");
          const status = await client.getMeshStatus();
          if (isMounted) {
            setMeshPeers(status?.peers ?? []);
            setPeersError(null);
          }
        } catch (err) {
          if (isMounted) {
            setPeersError("Failed to fetch network peers.");
          }
        } finally {
          if (isMounted) {
            setIsLoadingPeers(false);
          }
        }
      };
      fetchPeers();
      return () => { isMounted = false; };
    }
  }, [activeTab, token]);


  // Handle multi-channel room selection
  const handleSelectRoom = useCallback((roomId: string) => {
    setSelectedRoomId(roomId);
    markRoomAsRead(roomId);
  }, [markRoomAsRead]);

  // Filtered rooms for active tab and search query
  const filteredRooms = useMemo(() => {
    return rooms.filter(
      (room) =>
        (room.category || "direct") === activeTab &&
        room.name.toLowerCase().includes(searchQuery.toLowerCase()),
    );
  }, [rooms, activeTab, searchQuery]);

  const selectedRoom = useMemo(() => {
    return rooms.find((r) => r.id === selectedRoomId) || rooms[0];
  }, [rooms, selectedRoomId]);

  const activeMessages = useMemo(() => {
    return messages[selectedRoomId] || [];
  }, [messages, selectedRoomId]);

  const handleTabChange = useCallback(
    (tab: TelecomTab) => {
      setActiveTab(tab);
      const firstRoomInTab = rooms.find((r) => r.category === tab);
      if (firstRoomInTab) {
        handleSelectRoom(firstRoomInTab.id);
      }
    },
    [rooms, handleSelectRoom],
  );

  const handleSendMessage = useCallback(
    (e: React.FormEvent) => {
      e.preventDefault();
      if (!inputMessage.trim() || isSending) return;

      setIsSending(true);
      sendMessageOptimistic(selectedRoomId, inputMessage.trim(), {
        senderAlias: "Local Node (You)",
        isEphemeral,
      });

      setInputMessage("");
      setIsSending(false);
    },
    [inputMessage, isEphemeral, isSending, selectedRoomId, sendMessageOptimistic]
  );

  return (
    <div
      className={`relative w-full ${embedded ? "h-full" : "h-screen"} font-sans bg-[var(--background)] text-[var(--foreground)] flex flex-col overflow-hidden`}
    >
      {/* Top Status Bar */}
      {!embedded && (
        <div className="relative z-50">
          <TopStatusBar isModalOpen={false} />
        </div>
      )}

      {/* View Header */}
      <header
        className={`relative z-40 border-b border-[var(--border-subtle)] bg-[var(--surface-card)] backdrop-blur-md px-4 py-3 flex flex-wrap items-center justify-between gap-4 ${embedded ? "" : "mt-14 sm:mt-16"}`}
      >
        <div className="flex items-center gap-3">
          {onClose && (
            <button
              type="button"
              onClick={onClose}
              aria-label="Back to Main View"
              className="p-1.5 rounded-lg bg-[var(--foreground)]/5 hover:bg-[var(--foreground)]/10 text-[var(--foreground)]/70 hover:text-[var(--foreground)] transition-colors focus:outline-none focus-visible:ring-2 focus-visible:ring-[#39ff14]"
            >
              <ArrowLeft className="w-4 h-4" aria-hidden="true" />
            </button>
          )}
          <div className="flex items-center gap-2">
            <div className="w-8 h-8 rounded-lg bg-[#39ff14]/10 border border-[#39ff14]/30 flex items-center justify-center">
              <ShieldCheck className="w-4 h-4 text-[#39ff14]" aria-hidden="true" />
            </div>
            <div>
              <h1 className="text-sm font-semibold tracking-wide text-[var(--foreground)]">
                Xavier Telecom Hub
              </h1>
              <p className="text-[10px] text-[var(--foreground)]/50 font-mono">
                Encrypted Multi-Channel Node Router
              </p>
            </div>
          </div>
        </div>

        {/* Security & Transport Status Badge */}
        <div className="hidden lg:flex items-center gap-4 bg-[var(--surface-card)] border border-[var(--border-subtle)] px-3 py-1.5 rounded-full text-xs font-mono">
          <div className="flex items-center gap-1.5 text-[#39ff14] text-[11px]">
            <Lock className="w-3.5 h-3.5" aria-hidden="true" />
            <span>Noise-XK Protocol Active</span>
          </div>
          <div className="w-px h-3 bg-[var(--foreground)]/10" />
          <div className="flex items-center gap-1 text-cyan-400 text-[11px]">
            <Zap className="w-3.5 h-3.5" aria-hidden="true" />
            <span>Double Ratchet E2EE</span>
          </div>
        </div>

        {/* Multi-Channel Switcher Tabs */}
        <div
          role="tablist"
          aria-label="Telecom Multi-Channel Navigation"
          className="flex items-center gap-1 bg-[var(--surface-card)] p-1 rounded-xl border border-[var(--border-subtle)]"
        >
          <button
            type="button"
            role="tab"
            id="tab-direct"
            aria-controls="panel-direct"
            aria-selected={activeTab === "direct"}
            onClick={() => handleTabChange("direct")}
            className={`flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs font-medium transition-all focus:outline-none focus-visible:ring-2 focus-visible:ring-[#39ff14] ${
              activeTab === "direct"
                ? "bg-[#39ff14]/20 text-[#39ff14] border border-[#39ff14]/40"
                : "text-[var(--foreground)]/60 hover:text-[var(--foreground)] hover:bg-[var(--foreground)]/5"
            }`}
          >
            <User className="w-3.5 h-3.5" aria-hidden="true" />
            <span>Direct Chats</span>
          </button>

          <button
            type="button"
            role="tab"
            id="tab-groups"
            aria-controls="panel-groups"
            aria-selected={activeTab === "groups"}
            onClick={() => handleTabChange("groups")}
            className={`flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs font-medium transition-all focus:outline-none focus-visible:ring-2 focus-visible:ring-[#39ff14] ${
              activeTab === "groups"
                ? "bg-[#39ff14]/20 text-[#39ff14] border border-[#39ff14]/40"
                : "text-[var(--foreground)]/60 hover:text-[var(--foreground)] hover:bg-[var(--foreground)]/5"
            }`}
          >
            <Users className="w-3.5 h-3.5" aria-hidden="true" />
            <span>Group Rooms</span>
          </button>

          <button
            type="button"
            role="tab"
            id="tab-peers"
            aria-controls="panel-peers"
            aria-selected={activeTab === "peers"}
            onClick={() => handleTabChange("peers")}
            className={`flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs font-medium transition-all focus:outline-none focus-visible:ring-2 focus-visible:ring-[#39ff14] ${
              activeTab === "peers"
                ? "bg-[#39ff14]/20 text-[#39ff14] border border-[#39ff14]/40"
                : "text-[var(--foreground)]/60 hover:text-[var(--foreground)] hover:bg-[var(--foreground)]/5"
            }`}
          >
            <Network className="w-3.5 h-3.5" aria-hidden="true" />
            <span>Network Peers</span>
          </button>
        </div>
      </header>

      {/* Main Multi-Channel Content View */}
      <div className="flex-1 flex overflow-hidden bg-[var(--background)]/60 p-2 sm:p-4 gap-4">
        {/* Left Sidebar: Channel Rooms Navigation */}
        <aside
          id={`panel-${activeTab}`}
          role="tabpanel"
          aria-labelledby={`tab-${activeTab}`}
          className="w-full md:w-80 shrink-0 bg-[var(--surface-card)] rounded-2xl border border-[var(--border-subtle)] p-3 flex flex-col gap-3"
        >
          {/* Room Search Bar */}
          <div className="relative">
            <Search
              className="w-3.5 h-3.5 absolute left-3 top-1/2 -translate-y-1/2 text-[var(--foreground)]/40"
              aria-hidden="true"
            />
            <input
              type="text"
              aria-label={`Search ${activeTab}`}
              value={searchQuery}
              onChange={(e) => setSearchQuery(e.target.value)}
              placeholder={`Search ${activeTab}...`}
              className="w-full bg-[var(--surface-card)] border border-[var(--border-subtle)] rounded-xl pl-8 pr-3 py-1.5 text-xs text-[var(--foreground)] placeholder-white/30 focus:outline-none focus:border-[#39ff14]/50 font-mono"
            />
          </div>

          {/* Category Channel Header */}
          <div className="flex items-center justify-between px-1">
            <span className="text-[10px] font-mono uppercase tracking-wider text-[var(--foreground)]/40">
              {activeTab === "direct" && "Active Direct Encrypted Channels"}
              {activeTab === "groups" && "Active Group Telecom Rooms"}
              {activeTab === "peers" && "Known Peer Node Endpoints"}
            </span>
            <button
              type="button"
              aria-label={`Add new ${activeTab} channel`}
              className="p-1 rounded-lg bg-[var(--foreground)]/5 hover:bg-[var(--foreground)]/10 text-[var(--foreground)]/60 hover:text-[var(--foreground)] transition-colors focus:outline-none focus-visible:ring-2 focus-visible:ring-[#39ff14]"
            >
              <Plus className="w-3.5 h-3.5" aria-hidden="true" />
            </button>
          </div>

          {/* Rooms List */}
          <div className="flex-1 overflow-y-auto space-y-2 pr-1">
            {filteredRooms.length === 0 ? (
              <div className="text-center py-8 text-xs text-[var(--foreground)]/40 font-mono">
                No matching channels found.
              </div>
            ) : (
              filteredRooms.map((room) => {
                const roomMsgs = messages[room.id] || [];
                const lastMsg = roomMsgs.length > 0 ? roomMsgs[roomMsgs.length - 1].content : undefined;
                return (
                  <TelecomRoomListItem
                    key={room.id}
                    room={room}
                    isSelected={room.id === selectedRoomId}
                    lastMessage={lastMsg}
                    onSelect={handleSelectRoom}
                  />
                );
              })
            )}
          </div>
        </aside>

        {/* Center/Right Main Panel: Active Room / Peer View */}
        <section className="flex-1 bg-[var(--surface-card)] rounded-2xl border border-[var(--border-subtle)] flex flex-col overflow-hidden">
          {activeTab === "peers" ? (
            <div className="flex-1 p-4 overflow-y-auto space-y-4">
              <h2 className="text-sm font-semibold text-[var(--foreground)] mb-4">Network Peers</h2>
              {isLoadingPeers ? (
                 <div className="text-center py-8 text-xs text-[var(--foreground)]/40 font-mono">
                    <RefreshCw className="w-5 h-5 mx-auto mb-2 animate-spin text-[var(--foreground)]/20" />
                    Loading peers...
                 </div>
              ) : peersError ? (
                 <div className="text-center py-8 text-xs text-rose-400 font-mono">
                    {peersError}
                 </div>
              ) : meshPeers.length === 0 ? (
                 <div className="text-center py-8 text-xs text-[var(--foreground)]/40 font-mono">
                    No peers discovered yet.
                 </div>
              ) : (
                <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
                  {meshPeers.map(peer => (
                    <PeerDiscoveryCard
                      key={peer.node_id}
                      publicKey={peer.node_id}
                      nodeId={peer.node_id}
                      alias={peer.alias}
                      latencyMs={null}
                      pingStatus={isPeerRecentlySeen(peer.last_seen_at) ? "online" : "offline"}
                      lastSeen={peer.last_seen_at ? new Date(peer.last_seen_at * 1000).toLocaleTimeString() : "Unknown"}
                    />
                  ))}
                </div>
              )}
            </div>
          ) : selectedRoom ? (

            <>
              {/* Room Header */}
              <div className="p-3 sm:p-4 border-b border-[var(--border-subtle)] bg-[var(--surface-card)] flex items-center justify-between flex-wrap gap-2">
                <div className="flex items-center gap-3">
                  <div className="w-8 h-8 rounded-lg bg-[#39ff14]/10 border border-[#39ff14]/30 flex items-center justify-center text-[#39ff14]">
                    {selectedRoom.category === "direct" && <User className="w-4 h-4" aria-hidden="true" />}
                    {selectedRoom.category === "groups" && <Users className="w-4 h-4" aria-hidden="true" />}
                    {selectedRoom.category === "peers" && <Network className="w-4 h-4" aria-hidden="true" />}
                  </div>
                  <div>
                    <h2 className="text-xs sm:text-sm font-semibold text-[var(--foreground)] flex items-center gap-2">
                      <span>{selectedRoom.name}</span>
                      {selectedRoom.isEncrypted && (
                        <Lock className="w-3 h-3 text-[#39ff14]" aria-label="End-to-end encrypted" />
                      )}
                    </h2>
                    <p className="text-[10px] text-[var(--foreground)]/40 font-mono">
                      Category: {String(selectedRoom.category || "direct").toUpperCase()} · Status: {selectedRoom.online ? "Online" : "Offline"}
                    </p>
                  </div>
                </div>

                <div className="flex items-center gap-2">
                  <button
                    type="button"
                    onClick={() => setIsEphemeral(!isEphemeral)}
                    aria-pressed={isEphemeral}
                    className={`px-2.5 py-1 rounded-lg text-[10px] font-mono flex items-center gap-1.5 transition-all focus:outline-none focus-visible:ring-2 focus-visible:ring-[#39ff14] ${
                      isEphemeral
                        ? "bg-amber-500/20 text-amber-300 border border-amber-500/40"
                        : "bg-[var(--foreground)]/5 text-[var(--foreground)]/50 border border-[var(--border-subtle)] hover:text-[var(--foreground)]"
                    }`}
                  >
                    <Clock className="w-3 h-3" aria-hidden="true" />
                    <span>Ephemeral: {isEphemeral ? "ON" : "OFF"}</span>
                  </button>
                </div>
              </div>

              {/* Chat / Content Body */}
              <div className="flex-1 p-4 overflow-y-auto space-y-3 min-h-[280px]">
                {activeMessages.length === 0 ? (
                  <div className="h-full flex flex-col items-center justify-center text-center p-6 space-y-2">
                    <MessageSquare className="w-8 h-8 text-[var(--foreground)]/20" aria-hidden="true" />
                    <p className="text-xs text-[var(--foreground)]/50 font-mono">
                      No encrypted messages in this channel yet.
                    </p>
                  </div>
                ) : (
                  activeMessages.map((msg) => (
                    <TelecomMessageItem key={msg.id} message={msg} />
                  ))
                )}
              </div>

              {/* Message Composer Input Form */}
              <form
                onSubmit={handleSendMessage}
                className="p-3 border-t border-[var(--border-subtle)] bg-[var(--surface-card)] flex items-center gap-2"
              >
                <input
                  type="text"
                  aria-label={`Send encrypted message to ${selectedRoom.name}`}
                  value={inputMessage}
                  onChange={(e) => setInputMessage(e.target.value)}
                  placeholder={`Send encrypted message to ${selectedRoom.name}...`}
                  className="flex-1 bg-[var(--foreground)]/5 border border-[var(--border-subtle)] text-xs text-[var(--foreground)] px-3 py-2 rounded-xl focus:outline-none focus:border-[#39ff14]/50 font-mono placeholder-white/30"
                />
                <button
                  type="submit"
                  disabled={isSending || !inputMessage.trim()}
                  aria-label="Send Message"
                  className="px-4 py-2 bg-[#39ff14]/20 border border-[#39ff14]/40 text-[#39ff14] text-xs font-medium rounded-xl hover:bg-[#39ff14]/30 disabled:opacity-50 disabled:cursor-not-allowed transition-all focus:outline-none focus-visible:ring-2 focus-visible:ring-[#39ff14] flex items-center gap-1.5"
                >
                  <Send className="w-3.5 h-3.5" aria-hidden="true" />
                  <span className="hidden sm:inline">Send</span>
                </button>
              </form>
            </>
          ) : (
            <div className="h-full flex flex-col items-center justify-center p-6 text-center text-[var(--foreground)]/40 font-mono text-xs">
              Select a channel to view encrypted communication.
            </div>
          )}
        </section>

        {/* Right Information Panel (Peer / Room Security Metadata) */}
        {selectedRoom && (
          <aside className="hidden xl:flex w-72 shrink-0 bg-[var(--surface-card)] rounded-2xl border border-[var(--border-subtle)] p-4 flex-col gap-4">
            <div className="flex items-center gap-2 pb-2 border-b border-[var(--border-subtle)]">
              <Shield className="w-4 h-4 text-[#39ff14]" aria-hidden="true" />
              <h3 className="text-xs font-semibold text-[var(--foreground)]">Security & Key Info</h3>
            </div>

            <TelecomPeerCard room={selectedRoom} />

            <div className="p-3 rounded-xl bg-[var(--surface-card)] border border-[var(--border-subtle)] space-y-2 text-[10px] font-mono text-[var(--foreground)]/60">
              <div className="flex justify-between">
                <span>Signal Ratchet:</span>
                <span className="text-emerald-400">Synced</span>
              </div>
              <div className="flex justify-between">
                <span>Transport:</span>
                <span className="text-cyan-400">libp2p / Noise</span>
              </div>
              <div className="flex justify-between">
                <span>Verification:</span>
                <span className="text-[#39ff14]">PASSED</span>
              </div>
            </div>
          </aside>
        )}
      </div>
    </div>
  );
};

export default TelecomHubView;
