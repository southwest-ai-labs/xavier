import type React from "react";

export interface SkipLinkProps {
	targetId?: string;
	label?: string;
}

export default function SkipLink({
	targetId = "main-content",
	label = "Skip to main content",
}: SkipLinkProps) {
	const handleClick = (event: React.MouseEvent<HTMLAnchorElement>) => {
		event.preventDefault();
		const target = document.getElementById(targetId);
		if (!target) return;
		if (typeof target.scrollIntoView === "function") {
			target.scrollIntoView({ behavior: "auto", block: "start" });
		}
		target.focus({ preventScroll: false });
	};

	return (
		<a
			href={`#${targetId}`}
			onClick={handleClick}
			className="sr-only focus:not-sr-only focus:fixed focus:top-2 focus:left-2 focus:z-50 focus:px-4 focus:py-2 focus:rounded-lg focus:bg-[var(--accent)] focus:text-[var(--accent-foreground)] focus:font-semibold focus:text-sm focus:shadow-lg focus:outline-none focus:ring-2 focus:ring-[var(--border-focus)] focus:ring-offset-2 focus:ring-offset-[var(--background)]"
		>
			{label}
		</a>
	);
}
