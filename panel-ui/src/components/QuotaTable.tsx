import React from "react";

export interface QuotaRowData {
	provider: string;
	tier: string;
	tokens: string;
	rateLimitedUntil?: string | null;
	status: "green" | "yellow" | "red";
}

interface QuotaTableProps {
	quotas: QuotaRowData[];
}

const STATUS_META: Record<
	QuotaRowData["status"],
	{ dotClass: string; textClass: string; label: string }
> = {
	green: {
		dotClass: "bg-emerald-600 dark:bg-emerald-400 shadow-emerald-400/50",
		textClass: "text-emerald-700 dark:text-emerald-400",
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
		label: "Rate Limited",
	},
};

export function QuotaTable({ quotas }: QuotaTableProps) {
	if (quotas.length === 0) {
		return (
			<div
				data-testid="quota-table-empty"
				className="w-full p-6 border border-[var(--border-subtle)] rounded-2xl bg-[var(--surface-card)]/60 text-xs text-[var(--foreground-muted)] text-center"
			>
				No provider usage recorded yet.
			</div>
		);
	}

	return (
		<section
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
							Tokens (Today / Weekly)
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
		</section>
	);
}

const QuotaTableRow = React.memo(function QuotaTableRow({
	quota: q,
}: {
	quota: QuotaRowData;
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
				{q.tokens}
			</td>
			<td className="px-6 py-4">
				<div className="flex flex-col items-center justify-center gap-0.5">
					<div className="flex items-center gap-1.5">
						<span
							aria-hidden="true"
							className={`w-2 h-2 rounded-full shadow-[0_0_8px] ${meta.dotClass}`}
						/>
						<span className={`text-[11px] font-medium ${meta.textClass}`}>
							{meta.label}
						</span>
					</div>
					{q.rateLimitedUntil && (
						<span className="text-[10px] font-mono text-[var(--foreground-muted)]">
							Until {new Date(q.rateLimitedUntil).toLocaleTimeString()}
						</span>
					)}
				</div>
			</td>
		</tr>
	);
});
