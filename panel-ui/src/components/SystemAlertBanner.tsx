import { AlertTriangle, X } from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import React from "react";

export interface SystemAlert {
	id: string;
	level: string;
	message: string;
	component: string;
	created_at: string;
	retryLabel?: string;
}

interface SystemAlertBannerProps {
	alerts: SystemAlert[];
	onDismiss: (id: string) => void;
	onOpenConfig: () => void;
	onRetry?: () => void;
}

/**
 * ⚡ Bolt Performance Optimization
 *
 * 💡 What: Wrapped SystemAlertBanner in React.memo()
 * 🎯 Why: SystemAlertBanner is rendered in App.tsx and receives `systemAlerts` which are already memoized using useMemo.
 *         However, because the component itself was not wrapped in React.memo, it would re-render every time App.tsx
 *         re-rendered (e.g., during chat streaming or typing), causing unnecessary DOM reconciliation.
 * 📊 Impact: Eliminates unnecessary re-renders of the alert banner component and its children when parent state changes.
 */
export default React.memo(function SystemAlertBanner({
	alerts,
	onDismiss,
	onOpenConfig,
	onRetry,
}: SystemAlertBannerProps) {
	if (alerts.length === 0) return null;

	return (
		<div
			className="w-full max-w-3xl mx-auto px-4 mt-1 z-40 flex flex-col gap-2 shrink-0"
			data-testid="system-alert-banner"
		>
			<AnimatePresence>
				{alerts.map((alert) => {
					const isEmbeddingError = alert.message
						.toLowerCase()
						.includes("embedding backend unavailable");

					return (
						<motion.div
							key={alert.id}
							role="alert"
							aria-live="assertive"
							initial={{ opacity: 0, y: -12, scale: 0.98 }}
							animate={{ opacity: 1, y: 0, scale: 1 }}
							exit={{ opacity: 0, scale: 0.98, transition: { duration: 0.2 } }}
							className="bg-red-950/70 border border-red-500/50 backdrop-blur-md rounded-xl px-4 py-2.5 shadow-lg flex items-center justify-between gap-4 w-full"
						>
							<div className="flex items-start gap-2.5 min-w-0 flex-1">
								<div className="flex-shrink-0 mt-0.5">
									<AlertTriangle
										className="w-4 h-4 text-red-400"
										aria-hidden="true"
									/>
								</div>
								<div className="min-w-0 flex-1">
									<p className="text-xs sm:text-sm text-red-100 leading-snug">
										<span className="font-mono font-semibold text-red-300 mr-1.5">
											System Alert:
										</span>
										{alert.message}
									</p>

									{isEmbeddingError && (
										<div className="mt-2.5 bg-black/40 rounded p-2.5 text-xs text-red-100">
											<p className="mb-2">
												Fallo en embeddings locales. Configure una API externa
												en Ajustes, o recompile Xavier activando CUDA/GPU para
												soportar el modelo local.
											</p>
											<button
												type="button"
												onClick={onOpenConfig}
												className="px-3 py-1.5 bg-red-500/20 hover:bg-red-500/40 border border-red-500/30 rounded transition-colors text-red-100 font-medium focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-red-500/50 cursor-pointer"
											>
												Abrir Ajustes de API
											</button>
										</div>
									)}
								</div>
							</div>

							<div className="flex items-center gap-2 shrink-0">
								{onRetry && (
									<button
										type="button"
										onClick={onRetry}
										data-testid="system-alert-retry-btn"
										className="px-2.5 py-1 rounded-lg bg-red-500/25 hover:bg-red-500/40 border border-red-400/40 font-mono text-xs text-red-100 transition-colors cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-red-400/60"
									>
										{alert.retryLabel ?? "Retry"}
									</button>
								)}
								<button
									type="button"
									aria-label="Dismiss alert"
									title="Dismiss alert"
									onClick={() => onDismiss(alert.id)}
									className="p-1 rounded-lg text-red-300 hover:text-white hover:bg-red-500/20 transition-colors cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-red-400/60"
								>
									<X className="w-4 h-4" aria-hidden="true" />
								</button>
							</div>
						</motion.div>
					);
				})}
			</AnimatePresence>
		</div>
	);
});
