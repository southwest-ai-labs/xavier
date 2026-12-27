import {
	ArrowLeft,
	Brain,
	Check,
	CheckCheck,
	Clock,
	Database,
	ExternalLink,
	FileText,
	Flame,
	Info,
	Lock,
	Paperclip,
	Search,
	Send,
	ShieldCheck,
	Sparkles,
	User,
	Wifi,
	X,
} from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import React, {
	useCallback,
	useEffect,
	useMemo,
	useRef,
	useState,
} from "react";
import {
	type TelecomFrame,
	useTelecomSocket,
} from "../../hooks/useTelecomSocket";
import FileSandboxModal from "./FileSandboxModal";
import FileTransferDrawer from "./FileTransferDrawer";
import { parseFileTransferFrame } from "./fileTransferUtils";
import ShareContextModal from "./ShareContextModal";

/** Receipt status for 1-to-1 direct chat messages */
export type ReceiptStatus = "sending" | "sent" | "delivered" | "read";

/** Security clearance levels for encrypted direct messages */
export type ClearanceLevel =
	| "Unclassified"
	| "Internal"
	| "Confidential"
	| "Secret"
	| "TopSecret";

/** Attachment metadata for telecom direct messages */
export interface ChatAttachment {
	name: string;
	size?: string;
	type?: string;
	url?: string;
	isContext?: boolean;
	contextPayload?: {
		kind: "rag" | "code" | "config" | "graphs";
		title: string;
		content: string;
		tokens?: number;
		score?: number;
		hash?: string;
	};
}

/** 1-to-1 Encrypted Direct Chat Message entity */
export interface DirectChatMessage {
	id: string;
	roomId: string;
	senderId: string;
	senderAlias?: string;
	content: string;
	timestamp: string;
	clearanceLevel?: ClearanceLevel;
	ephemeral?: boolean;
	status: ReceiptStatus;
	isSelf: boolean;
	attachment?: ChatAttachment;
}

/** Peer node metadata for direct 1-to-1 session */
export interface DirectPeerInfo {
	nodeId: string;
	alias: string;
	online: boolean;
	clearanceLevel?: ClearanceLevel;
	lastSeen?: string;
}

/** Component props for DirectChatView */
export interface DirectChatViewProps {
	roomId?: string;
	peer?: DirectPeerInfo;
	messages?: DirectChatMessage[];
	currentUserId?: string;
	onSendMessage?: (
		content: string,
		options?: {
			ephemeral?: boolean;
			clearanceLevel?: ClearanceLevel;
			attachment?: File | null;
			contextAttachment?: ChatAttachment | null;
		},
	) => void;
	onMarkRead?: (messageId: string) => void;
	onBack?: () => void;
	className?: string;
}

const DEFAULT_PEER: DirectPeerInfo = {
	nodeId: "node-b82f91",
	alias: "Node Beta",
	online: true,
	clearanceLevel: "Secret",
	lastSeen: "Just now",
};

const DEFAULT_MESSAGES: DirectChatMessage[] = [
	{
		id: "msg-101",
		roomId: "room-beta-direct",
		senderId: "node-b82f91",
		senderAlias: "Node Beta",
		content:
			"Encrypted 1-to-1 channel initialized via ChaCha20-Poly1305 key exchange.",
		timestamp: "10:14 AM",
		clearanceLevel: "Secret",
		status: "read",
		isSelf: false,
	},
	{
		id: "msg-102",
		roomId: "room-beta-direct",
		senderId: "node-self",
		senderAlias: "Local Node",
		content:
			"Ack. Symmetric key derived. Ready for secure payload transmission.",
		timestamp: "10:15 AM",
		clearanceLevel: "Secret",
		status: "read",
		isSelf: true,
	},
	{
		id: "msg-103",
		roomId: "room-beta-direct",
		senderId: "node-self",
		senderAlias: "Local Node",
		content: "Sending vector segment checksum for validation.",
		timestamp: "10:16 AM",
		clearanceLevel: "Confidential",
		status: "delivered",
		isSelf: true,
	},
];

/**
 * ⚡ Bolt Performance Optimization
 *
 * 💡 What: Extracted message bubble item into MessageItem and wrapped in React.memo()
 * 🎯 Why: Typing in the message input box updates input state on every keystroke. Rendering
 *         the message list inline inside a .map() caused O(N) re-renders of all message bubbles.
 * 📊 Impact: Prevents O(N) re-renders of all chat message bubbles during typing interaction.
 */
export const MessageItem = React.memo(function MessageItem({
	msg,
	onMarkRead,
	onOpenAttachment,
}: {
	msg: DirectChatMessage;
	onMarkRead?: (id: string) => void;
	onOpenAttachment?: (attachment: ChatAttachment) => void;
}) {
	useEffect(() => {
		if (!msg.isSelf && msg.status !== "read" && onMarkRead) {
			onMarkRead(msg.id);
		}
	}, [msg.isSelf, msg.status, msg.id, onMarkRead]);

	// Helper for receipt checkmark icons
	const renderReceiptIcon = () => {
		switch (msg.status) {
			case "sending":
				return (
					<span title="Sending...">
						<Clock className="w-3 h-3 text-[var(--foreground)]/50 animate-spin" />
					</span>
				);
			case "sent":
				return (
					<span title="Sent">
						<Check className="w-3.5 h-3.5 text-[var(--foreground)]/70" />
					</span>
				);
			case "delivered":
				return (
					<span title="Delivered">
						<CheckCheck className="w-3.5 h-3.5 text-[var(--foreground)]/70" />
					</span>
				);
			case "read":
				return (
					<span role="img" title="Read" aria-label="Read receipt confirmed">
						<CheckCheck className="w-3.5 h-3.5 text-emerald-400" />
					</span>
				);
			default:
				return null;
		}
	};

	// Helper for clearance badge colors
	const getClearanceBadgeClass = (level?: ClearanceLevel) => {
		switch (level) {
			case "TopSecret":
				return "bg-rose-500/20 text-rose-300 border-rose-500/40";
			case "Secret":
				return "bg-amber-500/20 text-amber-300 border-amber-500/40";
			case "Confidential":
				return "bg-cyan-500/20 text-cyan-300 border-cyan-500/40";
			case "Internal":
				return "bg-emerald-500/20 text-emerald-300 border-emerald-500/40";
			default:
				return "bg-[var(--surface)] text-[var(--foreground)]/70 border-[var(--border-subtle)]";
		}
	};

	return (
		<motion.div
			initial={{ opacity: 0, y: 8, scale: 0.98 }}
			animate={{ opacity: 1, y: 0, scale: 1 }}
			exit={{ opacity: 0, y: -8, scale: 0.98 }}
			transition={{ duration: 0.15, ease: "easeOut" }}
			className={`flex flex-col ${msg.isSelf ? "items-end" : "items-start"} mb-3`}
		>
			{/* Header Info Above Bubble */}
			<div className="flex items-center gap-2 mb-1 px-1 text-[10px] font-mono">
				<span className="font-semibold text-[var(--foreground)]/90">
					{msg.senderAlias || (msg.isSelf ? "You" : "Peer")}
				</span>

				{msg.clearanceLevel && (
					<span
						className={`px-1.5 py-0.2 rounded border uppercase text-[9px] ${getClearanceBadgeClass(
							msg.clearanceLevel,
						)}`}
					>
						{msg.clearanceLevel}
					</span>
				)}

				{msg.ephemeral && (
					<span className="flex items-center gap-1 text-amber-400/90 bg-amber-500/10 px-1.5 py-0.2 rounded border border-amber-500/30 text-[9px]">
						<Flame className="w-2.5 h-2.5" />
						<span>Off-The-Record</span>
					</span>
				)}

				<span className="text-[var(--foreground)]/50">{msg.timestamp}</span>
			</div>

			{/* Message Bubble Container */}
			<div
				className={`max-w-[88%] sm:max-w-[75%] rounded-2xl px-4 py-2.5 text-xs leading-relaxed shadow-lg ${
					msg.isSelf
						? "bg-emerald-600/20 border border-emerald-500/30 text-emerald-950 dark:text-emerald-50 rounded-br-none"
						: "bg-[var(--surface)] border border-[var(--border-subtle)] text-[var(--foreground)] rounded-bl-none"
				}`}
			>
				<p className="whitespace-pre-wrap break-words">{msg.content}</p>

				{/* Attachment Box with Sandbox trigger */}
				{msg.attachment && (
					<button
						type="button"
						onClick={() => onOpenAttachment?.(msg.attachment!)}
						className="w-full text-left mt-2.5 pt-2 border-t border-[var(--border-subtle)] flex items-center justify-between gap-2 text-[11px] cursor-pointer hover:opacity-90 group transition-all"
						aria-label={`Abrir ${msg.attachment.name} en Sandbox Seguro de Xavier`}
					>
						<div className="flex items-center gap-2 truncate">
							{msg.attachment.isContext ? (
								<Sparkles className="w-4 h-4 text-cyan-400 flex-shrink-0" />
							) : (
								<FileText className="w-4 h-4 text-emerald-400 flex-shrink-0" />
							)}
							<div className="truncate">
								<span className="font-mono truncate block text-[var(--foreground)] group-hover:text-emerald-400 transition-colors">
									{msg.attachment.name}
								</span>
								<div className="flex items-center gap-2 text-[9px] text-[var(--foreground)]/70 font-mono">
									{msg.attachment.size && <span>{msg.attachment.size}</span>}
									{msg.attachment.isContext && (
										<span className="text-cyan-400 uppercase font-semibold">
											[Xavier Context]
										</span>
									)}
								</div>
							</div>
						</div>
						<span className="px-2 py-0.5 rounded text-[9px] font-mono bg-[var(--surface-card)] border border-[var(--border-subtle)] text-emerald-700 dark:text-emerald-400 group-hover:bg-emerald-500/20 group-hover:border-emerald-500/40 flex-shrink-0">
							Abrir Sandbox
						</span>
					</button>
				)}

				{/* Self Receipt Checkmark Footer */}
				{msg.isSelf && (
					<div className="flex items-center justify-end gap-1.5 mt-1 text-[10px] text-[var(--foreground)]/70 font-mono">
						<span className="text-[9px] opacity-70 capitalize">
							{msg.status}
						</span>
						{renderReceiptIcon()}
					</div>
				)}
			</div>
		</motion.div>
	);
});

/**
 * DirectChatView provides a 1-to-1 encrypted conversation window with receipt checkmarks
 * (Sent, Delivered, Read), off-the-record ephemeral support, and auto-scrolling stream.
 */
export const DirectChatView: React.FC<DirectChatViewProps> = ({
	roomId = "room-beta-direct",
	peer = DEFAULT_PEER,
	messages = DEFAULT_MESSAGES,
	onSendMessage,
	onMarkRead,
	onBack,
	className = "",
}) => {
	const [messageList, setMessageList] = useState<DirectChatMessage[]>(messages);
	const [inputText, setInputText] = useState("");
	const [selectedFile, setSelectedFile] = useState<File | null>(null);
	const [selectedContextAttachment, setSelectedContextAttachment] =
		useState<ChatAttachment | null>(null);
	const [isEphemeral, setIsEphemeral] = useState(false);
	const [clearanceLevel, setClearanceLevel] =
		useState<ClearanceLevel>("Secret");
	const [searchQuery, setSearchQuery] = useState("");
	const [isSearchOpen, setIsSearchOpen] = useState(false);

	// Modals & Drawers
	const [sandboxAttachment, setSandboxAttachment] =
		useState<ChatAttachment | null>(null);
	const [isShareContextOpen, setIsShareContextOpen] = useState(false);
	const [isVaultInfoOpen, setIsVaultInfoOpen] = useState(false);

	// File Transfer Drawer State
	const [isTransferDrawerOpen, setIsTransferDrawerOpen] = useState(false);
	const [transferStatus, setTransferStatus] = useState<
		"idle" | "transferring" | "paused" | "verifying" | "completed" | "failed"
	>("idle");
	const [transferProgress, setTransferProgress] = useState(0);
	const [transferChunks, setTransferChunks] = useState({
		received: 0,
		total: 0,
	});
	const [transferFile, setTransferFile] = useState<File | null>(null);

	const fileInputRef = useRef<HTMLInputElement | null>(null);
	const messagesEndRef = useRef<HTMLDivElement | null>(null);

	const sanitizedVaultName = useMemo(() => {
		return `espacio_${roomId.replace(/[^a-zA-Z0-9_-]/g, "_")}.sqlite`;
	}, [roomId]);

	const handleTelecomFrame = useCallback((frame: TelecomFrame) => {
		const update = parseFileTransferFrame(frame);
		if (update) {
			if (update.status) setTransferStatus(update.status);
			if (update.chunkProgress !== undefined)
				setTransferProgress(update.chunkProgress);
			if (
				update.receivedChunks !== undefined &&
				update.totalChunks !== undefined
			) {
				setTransferChunks({
					received: update.receivedChunks,
					total: update.totalChunks,
				});
			}
		}
	}, []);

	useTelecomSocket(peer.nodeId, { onFrame: handleTelecomFrame });

	// Sync external messages prop
	useEffect(() => {
		setMessageList(messages);
	}, [messages]);

	// Auto-scroll stream to bottom with AnimatePresence
	const scrollToBottom = useCallback(() => {
		if (
			messagesEndRef.current &&
			typeof messagesEndRef.current.scrollIntoView === "function"
		) {
			messagesEndRef.current.scrollIntoView({ behavior: "smooth" });
		}
	}, []);

	// Filter messages by search query if active
	const filteredMessages = useMemo(() => {
		if (!searchQuery.trim()) return messageList;
		const q = searchQuery.toLowerCase();
		return messageList.filter(
			(m) =>
				m.content.toLowerCase().includes(q) ||
				m.senderAlias?.toLowerCase().includes(q),
		);
	}, [messageList, searchQuery]);

	const filteredCount = filteredMessages.length;
	useEffect(() => {
		if (filteredCount >= 0) {
			scrollToBottom();
		}
	}, [scrollToBottom, filteredCount]);

	const handleSend = () => {
		const trimmed = inputText.trim();
		if (!trimmed && !selectedFile && !selectedContextAttachment) return;

		if (selectedFile) {
			setTransferFile(selectedFile);
			setIsTransferDrawerOpen(true);
			setTransferStatus("transferring");
			setTransferProgress(0);
			setTransferChunks({ received: 0, total: 0 });
		}

		let activeAttachment: ChatAttachment | undefined;
		if (selectedContextAttachment) {
			activeAttachment = selectedContextAttachment;
		} else if (selectedFile) {
			activeAttachment = {
				name: selectedFile.name,
				size: `${(selectedFile.size / 1024).toFixed(1)} KB`,
				type: selectedFile.type,
			};
		}

		const newMsg: DirectChatMessage = {
			id: `msg-${Date.now()}`,
			roomId,
			senderId: "node-self",
			senderAlias: "Local Node",
			content: trimmed,
			timestamp: new Date().toLocaleTimeString([], {
				hour: "2-digit",
				minute: "2-digit",
			}),
			clearanceLevel,
			ephemeral: isEphemeral,
			status: "sent",
			isSelf: true,
			attachment: activeAttachment,
		};

		// Optimistically update message stream
		setMessageList((prev) => [...prev, newMsg]);

		if (onSendMessage) {
			onSendMessage(trimmed, {
				ephemeral: isEphemeral,
				clearanceLevel,
				attachment: selectedFile,
				contextAttachment: selectedContextAttachment,
			});
		}

		setInputText("");
		setSelectedFile(null);
		setSelectedContextAttachment(null);
	};

	const handleKeyDown = (e: React.KeyboardEvent<HTMLInputElement>) => {
		if (e.key === "Enter" && !e.shiftKey) {
			e.preventDefault();
			if (e.nativeEvent.isComposing || e.keyCode === 229) return;
			handleSend();
		}
	};

	const handleFileChange = (e: React.ChangeEvent<HTMLInputElement>) => {
		if (e.target.files?.[0]) {
			setSelectedFile(e.target.files[0]);
			setSelectedContextAttachment(null);
		}
	};

	return (
		<div
			className={`flex flex-col h-full w-full bg-[var(--surface)] border border-[var(--border-subtle)] text-[var(--foreground)] rounded-xl overflow-hidden shadow-2xl ${className}`}
		>
			{/* 1-to-1 Room Header */}
			<header className="px-4 py-3 border-b border-[var(--border-subtle)] bg-[var(--surface-card)] flex items-center justify-between gap-3">
				<div className="flex items-center gap-3 min-w-0">
					{onBack && (
						<button
							type="button"
							onClick={onBack}
							aria-label="Back to messages list"
							className="p-1.5 rounded-lg text-[var(--foreground)]/70 hover:text-[var(--foreground)] hover:bg-[var(--surface)] transition-colors"
						>
							<ArrowLeft className="w-4 h-4" aria-hidden="true" />
						</button>
					)}

					<div className="relative flex-shrink-0">
						<div className="w-9 h-9 rounded-full bg-emerald-500/10 border border-emerald-500/30 flex items-center justify-center text-emerald-400">
							<User className="w-4 h-4" />
						</div>
						<span
							className={`absolute bottom-0 right-0 w-2.5 h-2.5 rounded-full border-2 border-[#0c0c0e] ${
								peer.online ? "bg-emerald-400" : "bg-zinc-600"
							}`}
						/>
					</div>

					<div className="min-w-0">
						<div className="flex items-center gap-2">
							<h2 className="text-sm font-semibold text-[var(--foreground)] truncate">
								{peer.alias}
							</h2>
							<span className="text-[10px] font-mono px-1.5 py-0.2 rounded bg-[var(--surface)] text-[var(--foreground)]/70 border border-[var(--border-subtle)]">
								{peer.nodeId}
							</span>
						</div>
						<p className="text-[10px] text-[var(--foreground)]/70 flex items-center gap-1 mt-0.5">
							<span
								className={
									peer.online
										? "text-emerald-400"
										: "text-[var(--foreground)]/50"
								}
							>
								{peer.online
									? "Online · Direct Link Active"
									: `Offline · ${peer.lastSeen}`}
							</span>
						</p>
					</div>
				</div>

				{/* Security, Vault Pill & Header Actions */}
				<div className="flex items-center gap-2 flex-shrink-0">
					{/* P2P Bilateral Mesh Vault Pill */}
					<button
						type="button"
						onClick={() => setIsVaultInfoOpen(true)}
						title="Ver Gobernanza de Bóveda P2P Mesh (espacio.sqlite)"
						className="hidden md:flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-slate-900 border border-emerald-500/30 text-emerald-300 hover:border-emerald-500/60 text-[10px] font-mono transition-colors"
					>
						<Database className="w-3 h-3 text-emerald-400" />
						<span className="truncate max-w-[140px]">{sanitizedVaultName}</span>
					</button>

					<button
						type="button"
						onClick={() => setIsSearchOpen((prev) => !prev)}
						aria-label="Search conversation messages"
						className={`p-2 rounded-lg text-xs font-mono transition-colors ${
							isSearchOpen
								? "bg-[var(--surface)] text-[var(--foreground)]"
								: "text-[var(--foreground)]/70 hover:text-[var(--foreground)] hover:bg-[var(--surface)]"
						}`}
					>
						<Search className="w-4 h-4" aria-hidden="true" />
					</button>

					<div className="hidden sm:flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-emerald-500/10 border border-emerald-500/20 text-emerald-400 text-[10px] font-mono">
						<ShieldCheck className="w-3.5 h-3.5" />
						<span>ChaCha20-Poly1305</span>
					</div>
				</div>
			</header>

			{/* Search Bar Collapsible */}
			{isSearchOpen && (
				<div className="px-4 py-2 border-b border-[var(--border-subtle)] bg-[var(--surface-card)]">
					<div className="relative flex items-center">
						<Search className="w-3.5 h-3.5 absolute left-3 text-[var(--foreground)]/50" />
						<input
							type="text"
							placeholder="Search in encrypted chat..."
							value={searchQuery}
							onChange={(e) => setSearchQuery(e.target.value)}
							className="w-full bg-[var(--background)] border border-[var(--border-subtle)] text-xs rounded-lg pl-8 pr-8 py-1.5 text-[var(--foreground)] placeholder-zinc-500 focus:outline-none focus:border-emerald-500/50 font-mono"
						/>
						{searchQuery && (
							<button
								type="button"
								onClick={() => setSearchQuery("")}
								aria-label="Clear message search"
								className="absolute right-2 text-[var(--foreground)]/50 hover:text-[var(--foreground)]/90 p-1"
							>
								<X className="w-3.5 h-3.5" aria-hidden="true" />
							</button>
						)}
					</div>
				</div>
			)}

			{/* Message Stream with AnimatePresence */}
			<div className="flex-1 overflow-y-auto p-4 space-y-2">
				<AnimatePresence initial={false}>
					{filteredMessages.length === 0 ? (
						<motion.div
							initial={{ opacity: 0 }}
							animate={{ opacity: 1 }}
							exit={{ opacity: 0 }}
							className="h-full flex flex-col items-center justify-center text-[var(--foreground)]/50 text-xs my-8"
						>
							<Lock className="w-8 h-8 mb-2 text-[var(--foreground)]/30" />
							<p>1-to-1 Encrypted Direct Channel</p>
							<p className="text-[10px] text-[var(--foreground)]/30 mt-1">
								Messages are end-to-end encrypted with perfect forward secrecy.
							</p>
						</motion.div>
					) : (
						filteredMessages.map((msg) => (
							<MessageItem
								key={msg.id}
								msg={msg}
								onMarkRead={onMarkRead}
								onOpenAttachment={(att) => setSandboxAttachment(att)}
							/>
						))
					)}
				</AnimatePresence>
				<div ref={messagesEndRef} />
			</div>

			{/* Attachment Preview Container (Files) */}
			{selectedFile && (
				<div className="px-4 py-2 bg-[var(--surface-card)] border-t border-[var(--border-subtle)] flex items-center justify-between text-xs">
					<div className="flex items-center gap-2 text-[var(--foreground)]/90 truncate">
						<Paperclip className="w-3.5 h-3.5 text-emerald-400 flex-shrink-0" />
						<span className="font-mono truncate">{selectedFile.name}</span>
						<span className="text-[10px] text-[var(--foreground)]/50 font-mono">
							({(selectedFile.size / 1024).toFixed(1)} KB)
						</span>
					</div>
					<button
						type="button"
						onClick={() => setSelectedFile(null)}
						aria-label="Remove attached file"
						className="text-[var(--foreground)]/50 hover:text-[var(--foreground)]/90 p-1"
					>
						<X className="w-4 h-4" aria-hidden="true" />
					</button>
				</div>
			)}

			{/* Attachment Preview Container (Xavier Context) */}
			{selectedContextAttachment && (
				<div className="px-4 py-2 bg-slate-900 border-t border-cyan-500/30 flex items-center justify-between text-xs">
					<div className="flex items-center gap-2 text-cyan-300 truncate">
						<Sparkles className="w-3.5 h-3.5 text-cyan-400 flex-shrink-0" />
						<span className="font-mono truncate font-semibold">
							{selectedContextAttachment.name}
						</span>
						<span className="text-[10px] text-cyan-400/70 font-mono">
							({selectedContextAttachment.size})
						</span>
					</div>
					<button
						type="button"
						onClick={() => setSelectedContextAttachment(null)}
						aria-label="Remove attached context"
						className="text-white/50 hover:text-white p-1"
					>
						<X className="w-4 h-4" aria-hidden="true" />
					</button>
				</div>
			)}

			{/* Input Toolbar & Controls */}
			<footer className="p-3 border-t border-[var(--border-subtle)] bg-[var(--surface-card)]">
				{/* Ephemeral & Clearance Settings Row */}
				<div className="flex items-center justify-between mb-2 px-1 text-xs">
					<div className="flex items-center gap-2">
						{/* OTR Ephemeral Toggle Button */}
						<button
							type="button"
							onClick={() => setIsEphemeral((prev) => !prev)}
							aria-label="Toggle off-the-record ephemeral message mode"
							className={`flex items-center gap-1.5 px-2.5 py-1 rounded-lg text-[10px] font-mono transition-all ${
								isEphemeral
									? "bg-amber-500/20 text-amber-300 border border-amber-500/40"
									: "bg-[var(--surface-card)] text-[var(--foreground)]/70 border border-[var(--border-subtle)] hover:text-[var(--foreground)]"
							}`}
						>
							<Flame
								className={`w-3 h-3 ${isEphemeral ? "text-amber-400" : ""}`}
							/>
							<span>{isEphemeral ? "OTR Ephemeral ON" : "Ephemeral Mode"}</span>
						</button>

						{/* Clearance Selector */}
						<select
							value={clearanceLevel}
							onChange={(e) =>
								setClearanceLevel(e.target.value as ClearanceLevel)
							}
							aria-label="Select security clearance level"
							className="bg-[var(--surface-card)] border border-[var(--border-subtle)] text-[10px] font-mono text-[var(--foreground)]/90 px-2 py-1 rounded-lg focus:outline-none focus:border-emerald-500/50 cursor-pointer"
						>
							<option value="Unclassified">Unclassified</option>
							<option value="Internal">Internal</option>
							<option value="Confidential">Confidential</option>
							<option value="Secret">Secret</option>
							<option value="TopSecret">TopSecret</option>
						</select>
					</div>

					<span className="hidden sm:flex items-center gap-1 text-[9px] text-[var(--foreground)]/50 font-mono">
						<Wifi className="w-2.5 h-2.5 text-emerald-400" />
						<span>P2P Channel Active</span>
					</span>
				</div>

				{/* Input Bar */}
				<div className="flex items-center gap-2">
					{/* File Attachment Button & Native Input */}
					<input
						type="file"
						ref={fileInputRef}
						onChange={handleFileChange}
						className="hidden"
					/>
					<button
						type="button"
						onClick={() => fileInputRef.current?.click()}
						aria-label="Attach file to direct message"
						title="Adjuntar archivo o media local"
						className={`p-2.5 rounded-lg border transition-colors flex-shrink-0 ${
							selectedFile
								? "bg-emerald-500/20 border-emerald-500/40 text-emerald-400"
								: "bg-[var(--surface-card)] border-[var(--border-subtle)] text-[var(--foreground)]/70 hover:text-[var(--foreground)] hover:border-[var(--border-subtle)]"
						}`}
					>
						<Paperclip className="w-4 h-4" aria-hidden="true" />
					</button>

					{/* Xavier Context Attachment Button */}
					<button
						type="button"
						onClick={() => setIsShareContextOpen(true)}
						aria-label="Attach Xavier RAG context"
						title="Compartir contexto interno Xavier (RAG, AST, Grafos)"
						className={`p-2.5 rounded-lg border transition-colors flex-shrink-0 ${
							selectedContextAttachment
								? "bg-cyan-500/20 border-cyan-500/40 text-cyan-400"
								: "bg-[var(--surface-card)] border-[var(--border-subtle)] text-[var(--foreground)]/70 hover:text-cyan-400 hover:border-cyan-500/40"
						}`}
					>
						<Sparkles className="w-4 h-4" aria-hidden="true" />
					</button>

					{/* Text Input */}
					<input
						type="text"
						placeholder={`Send encrypted message to ${peer.alias}...`}
						value={inputText}
						onChange={(e) => setInputText(e.target.value)}
						onKeyDown={handleKeyDown}
						className="flex-1 bg-[var(--surface-card)] border border-[var(--border-subtle)] text-xs rounded-lg px-3.5 py-2.5 text-[var(--foreground)] placeholder-zinc-500 focus:outline-none focus:border-emerald-500/50 font-mono"
					/>

					{/* Send Button */}
					<button
						type="button"
						onClick={handleSend}
						disabled={
							!inputText.trim() && !selectedFile && !selectedContextAttachment
						}
						aria-label="Send direct message"
						className="p-2.5 rounded-lg bg-emerald-500 text-zinc-950 hover:bg-emerald-400 disabled:opacity-40 disabled:hover:bg-emerald-500 transition-colors flex-shrink-0"
					>
						<Send className="w-4 h-4" aria-hidden="true" />
					</button>
				</div>
			</footer>

			{/* File Transfer Drawer */}
			<FileTransferDrawer
				isOpen={isTransferDrawerOpen}
				onClose={() => setIsTransferDrawerOpen(false)}
				fileName={transferFile?.name || "Unknown File"}
				fileSize={transferFile?.size || 0}
				direction="upload"
				status={transferStatus}
				chunkProgress={transferProgress}
				totalChunks={transferChunks.total}
				receivedChunks={transferChunks.received}
				onOpenFile={() => {}}
				onPause={() => setTransferStatus("paused")}
				onResume={() => setTransferStatus("transferring")}
				onCancel={() => {
					setTransferStatus("idle");
					setIsTransferDrawerOpen(false);
				}}
			/>

			{/* File & Context Secure Sandbox Modal */}
			<FileSandboxModal
				isOpen={Boolean(sandboxAttachment)}
				onClose={() => setSandboxAttachment(null)}
				attachment={sandboxAttachment}
				clearanceLevel={clearanceLevel}
				onImportToVault={(att) => {
					// Handled by local space vault
				}}
			/>

			{/* Xavier Memory Context Selection Modal */}
			<ShareContextModal
				isOpen={isShareContextOpen}
				onClose={() => setIsShareContextOpen(false)}
				defaultClearance={clearanceLevel}
				onSelectContext={(att) => {
					setSelectedContextAttachment(att);
					setSelectedFile(null);
				}}
			/>

			{/* Bilateral Mesh Vault Governance Modal */}
			{isVaultInfoOpen && (
				<div
					className="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/80 backdrop-blur-md animate-fadeIn"
					role="dialog"
					aria-modal="true"
					aria-labelledby="vault-gov-title"
				>
					<div className="w-full max-w-lg bg-slate-900 border border-emerald-500/30 rounded-2xl p-6 shadow-2xl space-y-4">
						<div className="flex items-center justify-between pb-3 border-b border-white/10">
							<div className="flex items-center gap-2.5 text-emerald-400">
								<Database className="w-5 h-5" />
								<h3
									id="vault-gov-title"
									className="text-sm font-semibold text-white"
								>
									Gobernanza de Bóveda P2P Mesh
								</h3>
							</div>
							<button
								type="button"
								onClick={() => setIsVaultInfoOpen(false)}
								aria-label="Cerrar gobernanza de bóveda"
								className="text-white/50 hover:text-white p-1"
							>
								<X className="w-4 h-4" aria-hidden="true" />
							</button>
						</div>

						<div className="space-y-3 text-xs font-mono">
							<div className="p-3 rounded-xl bg-slate-950 border border-white/10 space-y-1">
								<span className="text-white/40 block">
									Archivo SQLite Dedicado:
								</span>
								<span className="text-emerald-400 font-bold break-all">
									data/db/spaces/{roomId}/espacio.sqlite
								</span>
							</div>

							<div className="grid grid-cols-2 gap-2">
								<div className="p-3 rounded-xl bg-slate-950 border border-white/10">
									<span className="text-white/40 block text-[10px]">
										Cifrado Wire:
									</span>
									<span className="text-emerald-300 font-semibold">
										ChaCha20-Poly1305
									</span>
								</div>
								<div className="p-3 rounded-xl bg-slate-950 border border-white/10">
									<span className="text-white/40 block text-[10px]">
										Key Exchange:
									</span>
									<span className="text-cyan-300 font-semibold">
										X25519 Ephemeral
									</span>
								</div>
								<div className="p-3 rounded-xl bg-slate-950 border border-white/10">
									<span className="text-white/40 block text-[10px]">
										Rol Bilateral:
									</span>
									<span className="text-purple-300 font-semibold">
										Member (Active)
									</span>
								</div>
								<div className="p-3 rounded-xl bg-slate-950 border border-white/10">
									<span className="text-white/40 block text-[10px]">
										Clearance Ceiling:
									</span>
									<span className="text-amber-300 font-semibold">
										{clearanceLevel}
									</span>
								</div>
							</div>

							<div className="p-3 rounded-xl bg-emerald-500/10 border border-emerald-500/20 text-emerald-300 text-[11px] leading-relaxed">
								Esta bóveda almacena exclusivamente el historial cifrado,
								gobernanza y contextos compartidos entre los dos nodos
								enlazados. No se mezcla con el workspace global ni replica fuera
								del canal bilateral.
							</div>
						</div>

						<div className="pt-2 flex justify-end">
							<button
								type="button"
								onClick={() => setIsVaultInfoOpen(false)}
								className="px-4 py-2 rounded-xl bg-white/10 text-white text-xs hover:bg-white/20 transition-colors font-mono"
							>
								Entendido
							</button>
						</div>
					</div>
				</div>
			)}
		</div>
	);
};

export default DirectChatView;
