import { RefreshCw } from "lucide-react";
import React from "react";

interface Quota {
	provider: string;
	tier: string;
	requests: string;
	tokens: string;
	reset: string;
	status: "green" | "yellow" | "red";
}

interface QuotaTableProps {
	quotas: Quota[];
}

const STATUS_META: Record<
	Quota["status"],
	{ dotClass: string; textClass: string; label: string }
> = {
	green: {
		dotClass: "bg-emerald-600 dark:bg-[#39ff14] shadow-[#39ff14]/50",
		textClass: "text-emerald-700 dark:text-[#39ff14]",
		label: "Healthy",
	},
	yellow: {
		dotClass: "bg-amber-500 dark:bg-yellow-400 shadow-yellow-400/50",
		textClass: "text-amber-700 dark:text-yellow-300",
		label: "Warning",
	},
	red: {
		dotClass: "bg-red-600 dark:bg-red-500 shadow-red-500/50",
		textClass: "text-red-700 dark:text-red-400",
		label: "Exceeded",
	},
};

export function QuotaTable({ quotas }: QuotaTableProps) {
	return (
		<div
			tabIndex={0}
			role="region"
			aria-label="Provider quotas"
			className="w-full overflow-x-auto border border-[var(--border-subtle)] rounded-2xl bg-[var(--surface-card)]/60 focus-visible:outline-2 focus-visible:outline-[var(--border-focus)]"
		>
			<table className="w-full text-left border-collapse">
				<thead>
					<tr className="bg-[var(--surface)] border-b border-[var(--border-subtle)]">
						<th
							scope="col"
							className="px-6 py-4 text-[10px] uppercase tracking-widest text-[var(--foreground-muted)] font-bold"
						>
							Provider
						</th>
						<th
							scope="col"
							className="px-6 py-4 text-[10px] uppercase tracking-widest text-[var(--foreground-muted)] font-bold"
						>
							Tier
						</th>
						<th
							scope="col"
							className="px-6 py-4 text-[10px] uppercase tracking-widest text-[var(--foreground-muted)] font-bold"
						>
							Requests
						</th>
						<th
							scope="col"
							className="px-6 py-4 text-[10px] uppercase tracking-widest text-[var(--foreground-muted)] font-bold"
						>
							Tokens
						</th>
						<th
							scope="col"
							className="px-6 py-4 text-[10px] uppercase tracking-widest text-[var(--foreground-muted)] font-bold"
						>
							Reset
						</th>
						<th
							scope="col"
							className="px-6 py-4 text-[10px] uppercase tracking-widest text-[var(--foreground-muted)] font-bold text-center"
						>
							Status
						</th>
					</tr>
				</thead>
				<tbody className="divide-y divide-[var(--border-subtle)]">
					{quotas.map((q) => (
						<QuotaTableRow key={q.provider} quota={q} />
					))}
				</tbody>
			</table>
		</div>
	);
}

/**
 * ⚡ Bolt Performance Optimization
 *
 * 💡 What: Extracted quota table row into QuotaTableRow and wrapped in React.memo()
 * 🎯 Why: Re-renders of QuotaTable (e.g. from parent component updates) caused O(N) array mapping and DOM reconciliation of all rows.
 * 📊 Impact: Eliminates unnecessary re-renders of table rows when parent state changes.
 */
const QuotaTableRow = React.memo(function QuotaTableRow({
	quota: q,
}: {
	quota: Quota;
}) {
	const meta = STATUS_META[q.status];
	return (
		<tr className="hover:bg-[var(--surface-hover)] transition-colors group">
			<td className="px-6 py-4">
				<div className="flex items-center gap-3">
					<span className="text-sm font-medium capitalize text-[var(--foreground)]">
						{q.provider}
					</span>
				</div>
			</td>
			<td className="px-6 py-4">
				<span className="text-xs text-[var(--foreground-muted)] bg-[var(--surface)] px-2 py-0.5 rounded border border-[var(--border-subtle)] uppercase tracking-tighter">
					{q.tier}
				</span>
			</td>
			<td className="px-6 py-4 font-mono text-xs text-[var(--foreground)]">
				{q.requests}
			</td>
			<td className="px-6 py-4 font-mono text-xs text-[var(--foreground)]">
				{q.tokens}
			</td>
			<td className="px-6 py-4">
				<div className="flex items-center gap-1.5 text-[var(--foreground-muted)] text-xs">
					<RefreshCw className="w-3 h-3" aria-hidden="true" />
					{q.reset}
				</div>
			</td>
			<td className="px-6 py-4">
				<div className="flex items-center justify-center gap-1.5">
					<span
						aria-hidden="true"
						className={`w-2 h-2 rounded-full shadow-[0_0_8px] ${meta.dotClass}`}
					/>
					<span className={`text-[11px] font-medium ${meta.textClass}`}>
						{meta.label}
					</span>
				</div>
			</td>
		</tr>
	);
});
