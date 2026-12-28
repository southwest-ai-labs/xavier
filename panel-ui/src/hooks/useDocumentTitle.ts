import { useEffect } from "react";

export const DEFAULT_DOCUMENT_TITLE_SUFFIX = "Xavier Panel";

export function useDocumentTitle(
	title: string,
	suffix: string = DEFAULT_DOCUMENT_TITLE_SUFFIX,
): void {
	useEffect(() => {
		const trimmed = title.trim();
		document.title = trimmed ? `${trimmed} - ${suffix}` : suffix;
	}, [title, suffix]);
}
