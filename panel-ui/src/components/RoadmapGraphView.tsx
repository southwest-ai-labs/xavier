import { ArrowLeft, Cpu, Play, X } from "lucide-react";
import { useCallback, useEffect, useMemo, useState } from "react";
import { authorizedFetch } from "../api/client";
import {
	canvasToForceData,
	codeViewToCanvas,
	memoryViewToCanvas,
} from "../api/graphAdapters";
import type { GraphData, GraphNode } from "../types";
import { mergeFilteredGraphUpdate } from "../utils/roadmapGraph";
import GraphCanvas from "./GraphCanvas";
import GraphView from "./GraphView";

type SubLayer = "roadmap" | "memory" | "code";

export interface RoadmapGraphViewProps {
	graphData: GraphData;
	onUpdateGraphData: (data: GraphData) => void;
	token?: string;
}

export default function RoadmapGraphView({
	graphData,
	onUpdateGraphData,
	token,
}: RoadmapGraphViewProps) {
	const [subLayer, setSubLayer] = useState<SubLayer>("roadmap");
	const [startDate, setStartDate] = useState<string>("");
	const [endDate, setEndDate] = useState<string>("");
	const [selectedMilestone, setSelectedMilestone] = useState<string>("all");

	const milestones = useMemo(() => {
		return Array.from(
			graphData.nodes.reduce((acc, n) => {
				if (n.milestone) acc.add(n.milestone);
				return acc;
			}, new Set<string>()),
		);
	}, [graphData.nodes]);

	const filteredGraphData = useMemo(() => {
		let nodes = graphData.nodes;
		if (startDate) nodes = nodes.filter((n) => !n.date || n.date >= startDate);
		if (endDate) nodes = nodes.filter((n) => !n.date || n.date <= endDate);
		if (selectedMilestone !== "all") {
			nodes = nodes.filter((n) => n.milestone === selectedMilestone);
		}
		const nodeIds = new Set(nodes.map((n) => n.id));
		const links = graphData.links.filter(
			(l) => nodeIds.has(String(l.source)) && nodeIds.has(String(l.target)),
		);
		return { nodes, links };
	}, [graphData, startDate, endDate, selectedMilestone]);

	const handleFilteredGraphUpdate = useCallback(
		(updated: GraphData) => {
			const visibleIds = new Set(filteredGraphData.nodes.map((n) => n.id));
			onUpdateGraphData(
				mergeFilteredGraphUpdate(graphData, visibleIds, updated),
			);
		},
		[filteredGraphData.nodes, graphData, onUpdateGraphData],
	);

	// Memory KG state
	const [memoryData, setMemoryData] = useState<GraphData>({
		nodes: [],
		links: [],
	});
	const [memoryLoading, setMemoryLoading] = useState(false);
	const [memoryError, setMemoryError] = useState<string | null>(null);
	const [isMemoryTruncated, setIsMemoryTruncated] = useState(false);

	const fetchMemoryGraph = useCallback(async () => {
		setMemoryLoading(true);
		setMemoryError(null);
		try {
			const activeWorkspace =
				typeof localStorage !== "undefined"
					? localStorage.getItem("xavier_active_workspace") || "default"
					: "default";
			const res = await authorizedFetch("/memory/graph/view", {
				headers: {
					"Content-Type": "application/json",
					"X-Workspace-Id": activeWorkspace,
				},
				token: token ?? "",
			});
			if (!res.ok) throw new Error(await res.text());
			const body = await res.json();
			const canvas = memoryViewToCanvas(body);
			setMemoryData(canvasToForceData(canvas));
			setIsMemoryTruncated(
				Boolean(body?.truncated || body?.is_truncated || canvas.truncated),
			);
		} catch (e: unknown) {
			setMemoryError(
				e instanceof Error ? e.message : "Failed to load memory graph",
			);
		} finally {
			setMemoryLoading(false);
		}
	}, [token]);

	const fetchMemoryNodeDetail = useCallback(
		async (node: GraphNode) => {
			try {
				const activeWorkspace =
					typeof localStorage !== "undefined"
						? localStorage.getItem("xavier_active_workspace") || "default"
						: "default";
				const res = await authorizedFetch(
					`/memory/graph/entities/${encodeURIComponent(node.id)}`,
					{
						headers: {
							"Content-Type": "application/json",
							"X-Workspace-Id": activeWorkspace,
						},
						token: token ?? "",
					},
				);
				if (res.ok) {
					return await res.json();
				}
			} catch (e) {
				console.warn("Could not load entity details", e);
			}
			return null;
		},
		[token],
	);

	// Code graph state
	const [codeStats, setCodeStats] = useState<{
		total_symbols: number;
		total_files: number;
	} | null>(null);
	const [codeData, setCodeData] = useState<GraphData>({ nodes: [], links: [] });
	const [codeLoading, setCodeLoading] = useState(false);
	const [codeError, setCodeError] = useState<string | null>(null);
	const [codeEgoQuery, setCodeEgoQuery] = useState<string | null>(null);

	const fetchCodeStatsAndGraph = useCallback(
		async (query: string | null = null) => {
			setCodeLoading(true);
			setCodeError(null);
			try {
				const activeWorkspace =
					typeof localStorage !== "undefined"
						? localStorage.getItem("xavier_active_workspace") || "default"
						: "default";
				const statsRes = await authorizedFetch("/code/stats", {
					headers: {
						"Content-Type": "application/json",
						"X-Workspace-Id": activeWorkspace,
					},
					token: token ?? "",
				});
				if (!statsRes.ok) throw new Error("Failed to load code statistics");
				const stats = await statsRes.json();
				setCodeStats(stats);

				if (stats.total_symbols > 0 || stats.total_files > 0) {
					const mode = query ? "ego" : "overview";
					let path = `/code/graph/view?mode=${mode}`;
					if (query) {
						path += `&query=${encodeURIComponent(query)}`;
					}
					const graphRes = await authorizedFetch(path, {
						headers: {
							"Content-Type": "application/json",
							"X-Workspace-Id": activeWorkspace,
						},
						token: token ?? "",
					});
					if (!graphRes.ok) throw new Error("Failed to load code graph view");
					const graphBody = await graphRes.json();
					setCodeData(canvasToForceData(codeViewToCanvas(graphBody)));
				} else {
					setCodeData({ nodes: [], links: [] });
				}
			} catch (e: unknown) {
				setCodeError(
					e instanceof Error ? e.message : "Failed to load code view",
				);
			} finally {
				setCodeLoading(false);
			}
		},
		[token],
	);

	const handleScanCodebase = async () => {
		setCodeLoading(true);
		setCodeError(null);
		try {
			const activeWorkspace =
				typeof localStorage !== "undefined"
					? localStorage.getItem("xavier_active_workspace") || "default"
					: "default";
			const res = await authorizedFetch("/code/scan", {
				method: "POST",
				headers: {
					"Content-Type": "application/json",
					"X-Workspace-Id": activeWorkspace,
				},
				token: token ?? "",
				body: JSON.stringify({ path: "src" }),
			});
			if (!res.ok) throw new Error(await res.text());
			await fetchCodeStatsAndGraph();
		} catch (e: unknown) {
			setCodeError(
				e instanceof Error ? e.message : "Codebase scan failed",
			);
		} finally {
			setCodeLoading(false);
		}
	};

	const handleNodeExpand = (node: GraphNode) => {
		setCodeEgoQuery(node.id);
		void fetchCodeStatsAndGraph(node.id);
	};

	const handleResetCodeOverview = () => {
		setCodeEgoQuery(null);
		void fetchCodeStatsAndGraph(null);
	};

	useEffect(() => {
		if (subLayer === "memory") {
			void fetchMemoryGraph();
		} else if (subLayer === "code") {
			void fetchCodeStatsAndGraph(codeEgoQuery);
		}

		const handleWorkspaceChange = () => {
			if (subLayer === "memory") {
				void fetchMemoryGraph();
			} else if (subLayer === "code") {
				void fetchCodeStatsAndGraph(codeEgoQuery);
			}
		};

		window.addEventListener("xavier:workspace-changed", handleWorkspaceChange);
		return () => {
			window.removeEventListener(
				"xavier:workspace-changed",
				handleWorkspaceChange,
			);
		};
	}, [subLayer, fetchMemoryGraph, fetchCodeStatsAndGraph, codeEgoQuery]);

	return (
		<div
			className="w-full h-full relative flex flex-col bg-[var(--background)] text-[var(--foreground)]"
			data-testid="roadmap-graph-view"
		>
			{/* Sub-tab switcher */}
			<div className="flex items-center justify-between px-4 sm:px-6 py-3 bg-[var(--surface)] border-b border-[var(--border-subtle)] shrink-0 z-20">
				<div
					role="tablist"
					aria-label="Knowledge layers"
					className="flex bg-[var(--surface-card)] p-1 rounded-xl gap-1 border border-[var(--border-subtle)] shadow-xs"
				>
					<button
						type="button"
						role="tab"
						id="tab-sub-roadmap"
						aria-controls="panel-sub-roadmap"
						aria-selected={subLayer === "roadmap"}
						tabIndex={subLayer === "roadmap" ? 0 : -1}
						onClick={() => setSubLayer("roadmap")}
						onKeyDown={(e) => {
							if (e.key === "ArrowRight") {
								document.getElementById("tab-sub-memory")?.focus();
								setSubLayer("memory");
							}
						}}
						className={`px-4 py-1.5 rounded-lg text-xs font-semibold tracking-wide transition-all focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-emerald-500 cursor-pointer ${
							subLayer === "roadmap"
								? "bg-emerald-500/15 text-emerald-600 dark:text-emerald-300 border border-emerald-500/30 font-bold shadow-xs"
								: "text-[var(--foreground-muted)] hover:text-[var(--foreground)] hover:bg-[var(--surface-hover)] border border-transparent"
						}`}
					>
						Roadmap
					</button>
					<button
						type="button"
						role="tab"
						id="tab-sub-memory"
						aria-controls="panel-sub-memory"
						aria-selected={subLayer === "memory"}
						tabIndex={subLayer === "memory" ? 0 : -1}
						onClick={() => setSubLayer("memory")}
						onKeyDown={(e) => {
							if (e.key === "ArrowLeft") {
								document.getElementById("tab-sub-roadmap")?.focus();
								setSubLayer("roadmap");
							} else if (e.key === "ArrowRight") {
								document.getElementById("tab-sub-code")?.focus();
								setSubLayer("code");
							}
						}}
						className={`px-4 py-1.5 rounded-lg text-xs font-semibold tracking-wide transition-all focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-emerald-500 cursor-pointer ${
							subLayer === "memory"
								? "bg-emerald-500/15 text-emerald-600 dark:text-emerald-300 border border-emerald-500/30 font-bold shadow-xs"
								: "text-[var(--foreground-muted)] hover:text-[var(--foreground)] hover:bg-[var(--surface-hover)] border border-transparent"
						}`}
					>
						Memory KG
					</button>
					<button
						type="button"
						role="tab"
						id="tab-sub-code"
						aria-controls="panel-sub-code"
						aria-selected={subLayer === "code"}
						tabIndex={subLayer === "code" ? 0 : -1}
						onClick={() => setSubLayer("code")}
						onKeyDown={(e) => {
							if (e.key === "ArrowLeft") {
								document.getElementById("tab-sub-memory")?.focus();
								setSubLayer("memory");
							}
						}}
						className={`px-4 py-1.5 rounded-lg text-xs font-semibold tracking-wide transition-all focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-emerald-500 cursor-pointer ${
							subLayer === "code"
								? "bg-emerald-500/15 text-emerald-600 dark:text-emerald-300 border border-emerald-500/30 font-bold shadow-xs"
								: "text-[var(--foreground-muted)] hover:text-[var(--foreground)] hover:bg-[var(--surface-hover)] border border-transparent"
						}`}
					>
						Code
					</button>
				</div>

				{subLayer === "code" && codeEgoQuery && (
					<button
						type="button"
						onClick={handleResetCodeOverview}
						className="flex items-center gap-1.5 px-3 py-1 rounded-lg bg-[var(--surface-card)] border border-[var(--border-subtle)] hover:bg-[var(--surface-hover)] text-[var(--foreground)] text-xs font-medium tracking-wide transition-colors cursor-pointer"
					>
						<ArrowLeft className="w-3.5 h-3.5" aria-hidden="true" />
						Reset to Overview
					</button>
				)}
			</div>

			{/* Sub-tab panels */}
			<div className="flex-1 min-h-0 relative">
				{subLayer === "roadmap" && (
					<div
						role="tabpanel"
						id="panel-sub-roadmap"
						aria-labelledby="tab-sub-roadmap"
						className="w-full h-full relative"
					>
						<div className="absolute bottom-6 left-1/2 -translate-x-1/2 z-30 flex flex-wrap gap-3 sm:gap-4 bg-[var(--surface-card)]/95 backdrop-blur-md p-3.5 rounded-xl border border-[var(--border-subtle)] shadow-2xl items-end max-w-[calc(100%-2rem)]">
							{(startDate || endDate || selectedMilestone !== "all") && (
								<button
									type="button"
									onClick={() => {
										setStartDate("");
										setEndDate("");
										setSelectedMilestone("all");
									}}
									className="h-7 w-7 rounded-lg bg-red-500/20 text-red-400 hover:bg-red-500/30 transition-colors flex items-center justify-center border border-transparent shrink-0 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-emerald-500/50 cursor-pointer"
									title="Clear Filters"
									aria-label="Clear roadmap filters"
								>
									<X className="w-3.5 h-3.5" aria-hidden="true" />
								</button>
							)}
							<div className="flex flex-col">
								<label
									htmlFor="roadmap-start-date"
									className="text-[10px] uppercase text-[var(--foreground-muted)] tracking-widest mb-1"
								>
									Start Date
								</label>
								<input
									id="roadmap-start-date"
									type="date"
									value={startDate}
									onChange={(e) => setStartDate(e.target.value)}
									className="h-7 bg-[var(--surface)] border border-[var(--border-subtle)] rounded-lg px-2 py-1 text-xs text-[var(--foreground)] outline-none focus:border-emerald-500 transition-colors"
								/>
							</div>
							<div className="flex flex-col">
								<label
									htmlFor="roadmap-end-date"
									className="text-[10px] uppercase text-[var(--foreground-muted)] tracking-widest mb-1"
								>
									End Date
								</label>
								<input
									id="roadmap-end-date"
									type="date"
									value={endDate}
									onChange={(e) => setEndDate(e.target.value)}
									className="h-7 bg-[var(--surface)] border border-[var(--border-subtle)] rounded-lg px-2 py-1 text-xs text-[var(--foreground)] outline-none focus:border-emerald-500 transition-colors"
								/>
							</div>
							<div className="flex flex-col">
								<label
									htmlFor="roadmap-milestone"
									className="text-[10px] uppercase text-[var(--foreground-muted)] tracking-widest mb-1"
								>
									Milestone
								</label>
								<select
									id="roadmap-milestone"
									value={selectedMilestone}
									onChange={(e) => setSelectedMilestone(e.target.value)}
									className="h-7 bg-[var(--surface)] border border-[var(--border-subtle)] rounded-lg px-2 py-1 text-xs text-[var(--foreground)] outline-none focus:border-emerald-500 transition-colors w-32"
								>
									<option value="all">All Milestones</option>
									{milestones.map((m) => (
										<option key={m} value={m}>
											{m}
										</option>
									))}
								</select>
							</div>
						</div>
						<GraphView
							data={filteredGraphData}
							onUpdateData={handleFilteredGraphUpdate}
							isFullGraphEmpty={graphData.nodes.length === 0}
						/>
					</div>
				)}

				{subLayer === "memory" && (
					<div
						role="tabpanel"
						id="panel-sub-memory"
						aria-labelledby="tab-sub-memory"
						className="w-full h-full relative"
					>
						<GraphCanvas
							data={memoryData}
							loading={memoryLoading}
							error={memoryError}
							emptyMessage="No entities yet — add memories to begin."
							isTruncated={isMemoryTruncated}
							onNodeSelect={fetchMemoryNodeDetail}
						/>
					</div>
				)}

				{subLayer === "code" && (
					<div
						role="tabpanel"
						id="panel-sub-code"
						aria-labelledby="tab-sub-code"
						className="w-full h-full relative"
					>
						{codeStats && codeStats.total_symbols === 0 && !codeLoading ? (
							<div className="absolute inset-0 z-20 flex items-center justify-center bg-[var(--background)]/80 p-6 backdrop-blur-sm">
								<div className="flex flex-col items-center max-w-sm text-center bg-[var(--surface-card)] border border-[var(--border-subtle)] rounded-2xl p-8 shadow-2xl">
									<Cpu className="w-12 h-12 text-emerald-500 mb-4" />
									<h3 className="text-lg font-medium text-[var(--foreground)] mb-2 tracking-tight">
										Scan Codebase
									</h3>
									<p className="text-xs text-[var(--foreground-muted)] leading-relaxed mb-6">
										Index symbols, classes, structs, and calls within your
										&quot;src/&quot; directory to navigate relationships.
									</p>
									<button
										type="button"
										onClick={handleScanCodebase}
										className="flex items-center justify-center gap-2 px-6 py-2.5 bg-emerald-500 text-slate-950 font-semibold tracking-wider uppercase text-xs rounded-xl hover:bg-emerald-400 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--border-focus)] transition-all duration-200 cursor-pointer"
									>
										<Play className="w-4 h-4 fill-current" />
										Scan Now
									</button>
								</div>
							</div>
						) : (
							<GraphCanvas
								data={codeData}
								loading={codeLoading}
								error={codeError}
								emptyMessage="No code graph overview available. Click scan if necessary."
								onNodeDoubleClick={handleNodeExpand}
								onNodeExpand={handleNodeExpand}
								isCodeMode={true}
							/>
						)}
					</div>
				)}
			</div>
		</div>
	);
}
