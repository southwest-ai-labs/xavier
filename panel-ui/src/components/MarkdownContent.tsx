import { Check, Copy } from "lucide-react";
import {
	Children,
	isValidElement,
	memo,
	type ReactNode,
	useCallback,
	useEffect,
	useRef,
	useState,
} from "react";
import ReactMarkdown, { type Components } from "react-markdown";
import rehypeHighlight from "rehype-highlight";
import remarkGfm from "remark-gfm";

interface MarkdownContentProps {
	content: string;
	className?: string;
	compact?: boolean;
}

function extractTextFromChildren(node: ReactNode): string {
	if (typeof node === "string" || typeof node === "number") {
		return String(node);
	}
	if (Array.isArray(node)) {
		return node.map(extractTextFromChildren).join("");
	}
	if (isValidElement<{ children?: ReactNode }>(node)) {
		return extractTextFromChildren(node.props.children);
	}
	return "";
}

function extractCodeLanguage(children: ReactNode): string {
	const childArray = Children.toArray(children);
	for (const child of childArray) {
		if (isValidElement<{ className?: string }>(child)) {
			const className = child.props.className || "";
			const match = /language-([\w-]+)/.exec(className);
			if (match?.[1]) {
				return match[1];
			}
		}
	}
	return "text";
}

function CodeBlock({ children }: { children?: ReactNode }) {
	const [copied, setCopied] = useState(false);
	const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

	useEffect(() => {
		return () => {
			if (timerRef.current) {
				clearTimeout(timerRef.current);
			}
		};
	}, []);

	const language = extractCodeLanguage(children);
	const rawCode = extractTextFromChildren(children).replace(/\n$/, "");

	const handleCopy = useCallback(async () => {
		try {
			await navigator.clipboard?.writeText(rawCode);
			setCopied(true);
			if (timerRef.current) {
				clearTimeout(timerRef.current);
			}
			timerRef.current = setTimeout(() => {
				setCopied(false);
			}, 1500);
		} catch {
			// Clipboard API unavailable
		}
	}, [rawCode]);

	return (
		<div
			className="my-2 rounded-lg border border-[var(--border-subtle)] bg-[var(--surface)] overflow-hidden"
			data-testid="markdown-code-block"
		>
			<div className="flex items-center justify-between px-3 py-1.5 bg-[var(--surface-card)] border-b border-[var(--border-subtle)]">
				<span
					className="font-mono text-[11px] text-[var(--foreground-muted)] lowercase select-none"
					data-testid="code-block-language"
				>
					{language}
				</span>
				<button
					type="button"
					onClick={() => void handleCopy()}
					aria-label={copied ? "Copied code" : "Copy code"}
					data-testid="copy-code-btn"
					className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded text-[11px] font-mono text-[var(--foreground-muted)] hover:text-[var(--foreground)] hover:bg-[var(--surface-hover)] transition-colors cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-focus)]"
				>
					{copied ? (
						<>
							<Check className="w-3.5 h-3.5 text-[var(--accent)]" aria-hidden="true" />
							<span>Copied</span>
						</>
					) : (
						<>
							<Copy className="w-3.5 h-3.5" aria-hidden="true" />
							<span>Copy</span>
						</>
					)}
				</button>
			</div>
			<pre className="p-3 font-mono text-xs leading-relaxed overflow-x-auto bg-[var(--background)]/60 text-[var(--foreground)] m-0">
				{children}
			</pre>
		</div>
	);
}

const LINK_CLASS_NAME =
	"text-[var(--accent)] underline underline-offset-2 hover:opacity-80 break-all";

const markdownComponents: Components = {
	h1: ({ children }) => (
		<h1 className="text-lg font-semibold tracking-tight text-[var(--foreground)] mt-3 mb-1.5 first:mt-0">
			{children}
		</h1>
	),
	h2: ({ children }) => (
		<h2 className="text-base font-semibold tracking-tight text-[var(--foreground)] mt-3 mb-1.5 first:mt-0">
			{children}
		</h2>
	),
	h3: ({ children }) => (
		<h3 className="text-sm font-semibold text-[var(--foreground)] mt-2.5 mb-1 first:mt-0">
			{children}
		</h3>
	),
	h4: ({ children }) => (
		<h4 className="text-xs font-semibold uppercase tracking-wider text-[var(--foreground-muted)] mt-2 mb-1 first:mt-0">
			{children}
		</h4>
	),
	p: ({ children }) => (
		<p className="leading-relaxed text-[var(--foreground)] my-1.5 first:mt-0 last:mb-0">
			{children}
		</p>
	),
	ul: ({ children }) => (
		<ul className="list-disc pl-5 space-y-1 my-1.5 text-[var(--foreground)]">
			{children}
		</ul>
	),
	ol: ({ children }) => (
		<ol className="list-decimal pl-5 space-y-1 my-1.5 text-[var(--foreground)]">
			{children}
		</ol>
	),
	li: ({ children }) => <li className="leading-relaxed">{children}</li>,
	blockquote: ({ children }) => (
		<blockquote className="border-l-2 border-[var(--accent)]/60 pl-3 my-2 text-[var(--foreground-muted)] italic">
			{children}
		</blockquote>
	),
	a: ({ href, children }) => (
		<a
			href={href}
			target="_blank"
			rel="noopener noreferrer"
			className={LINK_CLASS_NAME}
		>
			{children}
		</a>
	),
	img: ({ src, alt }) => {
		const label = alt?.trim() || src;
		if (!src) {
			return label ? <span>{label}</span> : null;
		}
		return (
			<a
				href={src}
				target="_blank"
				rel="noopener noreferrer"
				className={LINK_CLASS_NAME}
			>
				{label}
			</a>
		);
	},
	hr: () => <hr className="my-3 border-[var(--border-subtle)]" />,
	table: ({ children }) => (
		<div className="my-2 overflow-x-auto rounded-lg border border-[var(--border-subtle)]">
			<table className="w-full border-collapse text-xs text-left">
				{children}
			</table>
		</div>
	),
	thead: ({ children }) => (
		<thead className="bg-[var(--surface)] border-b border-[var(--border-subtle)] text-[var(--foreground)]">
			{children}
		</thead>
	),
	tbody: ({ children }) => (
		<tbody className="divide-y divide-[var(--border-subtle)]">
			{children}
		</tbody>
	),
	tr: ({ children }) => (
		<tr className="hover:bg-[var(--surface-hover)] transition-colors">
			{children}
		</tr>
	),
	th: ({ children }) => (
		<th className="px-3 py-2 font-semibold font-mono text-[11px] text-[var(--foreground)]">
			{children}
		</th>
	),
	td: ({ children }) => (
		<td className="px-3 py-2 text-[var(--foreground-muted)]">{children}</td>
	),
	pre: ({ children }) => <CodeBlock>{children}</CodeBlock>,
	code: ({ className, children, ...props }) => {
		const isBlockCode = Boolean(className?.includes("hljs") || className?.includes("language-"));
		if (isBlockCode) {
			return (
				<code className={`${className ?? ""} font-mono`} {...props}>
					{children}
				</code>
			);
		}
		return (
			<code
				className="font-mono text-[0.85em] px-1.5 py-0.5 rounded bg-[var(--surface)] border border-[var(--border-subtle)] text-[var(--accent)]"
				{...props}
			>
				{children}
			</code>
		);
	},
};

const REMARK_PLUGINS = [remarkGfm];
const REHYPE_PLUGINS = [rehypeHighlight];

export const MarkdownContent = memo(function MarkdownContent({
	content,
	className = "",
	compact = false,
}: MarkdownContentProps) {
	if (!content) {
		return null;
	}

	return (
		<div
			className={`markdown-content w-full break-words ${compact ? "text-xs" : "text-sm"} ${className}`}
			data-testid="markdown-content"
		>
			<ReactMarkdown
				remarkPlugins={REMARK_PLUGINS}
				rehypePlugins={REHYPE_PLUGINS}
				components={markdownComponents}
			>
				{content}
			</ReactMarkdown>
		</div>
	);
});

export default MarkdownContent;
