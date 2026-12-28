import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { MemoryEntry } from "../types";
import AppSidebar from "./AppSidebar";
import MemoryDetailModal from "./MemoryDetailModal";
import { MeshChatView } from "./Mesh/MeshChatView";
import MessagingConfigModal from "./MessagingConfigModal";
import { NodeConnectionModal } from "./modals/NodeConnectionModal";

vi.mock("./WorkspaceSelector", () => ({
	default: () => <div data-testid="workspace-selector-mock" />,
}));

vi.mock("../auth/AuthProvider", () => ({
	useAuthStore: (selector: (state: { token: string }) => unknown) =>
		selector({ token: "test-token" }),
}));

afterEach(() => {
	cleanup();
	vi.restoreAllMocks();
});

const sampleMemory: MemoryEntry = {
	id: "mem-12345678",
	kind: "fact",
	content: "Xavier supports [[HybridSearch]] and Escape dismissal.",
	source: "cli",
	priority: "medium",
	created_at: "2026-12-20T12:00:00Z",
};

describe("Overlay Escape dismissal and aria-hidden backdrops", () => {
	it("dismisses MemoryDetailModal on Escape and backdrop click", () => {
		const onClose = vi.fn();
		render(<MemoryDetailModal memory={sampleMemory} onClose={onClose} />);

		const backdrop = screen.getByTestId("memory-detail-backdrop");
		expect(backdrop.getAttribute("aria-hidden")).toBe("true");

		fireEvent.keyDown(window, { key: "Escape" });
		expect(onClose).toHaveBeenCalledTimes(1);

		fireEvent.click(backdrop);
		expect(onClose).toHaveBeenCalledTimes(2);
	});

	it("dismisses MessagingConfigModal on Escape and backdrop click", () => {
		vi.stubGlobal(
			"fetch",
			vi.fn(async () => new Response(JSON.stringify({}), { status: 200 })),
		);
		const onClose = vi.fn();
		render(<MessagingConfigModal onClose={onClose} />);

		const backdrop = screen.getByTestId("messaging-config-backdrop");
		expect(backdrop.getAttribute("aria-hidden")).toBe("true");

		fireEvent.keyDown(window, { key: "Escape" });
		expect(onClose).toHaveBeenCalledTimes(1);

		fireEvent.click(backdrop);
		expect(onClose).toHaveBeenCalledTimes(2);
	});

	it("dismisses NodeConnectionModal on Escape only when open", () => {
		const onClose = vi.fn();
		const { rerender } = render(
			<NodeConnectionModal
				isOpen={false}
				onClose={onClose}
				nodeStatus="connected"
				retryCount={0}
				remoteUrl=""
				onSaveRemoteUrl={vi.fn()}
			/>,
		);

		fireEvent.keyDown(window, { key: "Escape" });
		expect(onClose).not.toHaveBeenCalled();

		rerender(
			<NodeConnectionModal
				isOpen={true}
				onClose={onClose}
				nodeStatus="connected"
				retryCount={0}
				remoteUrl=""
				onSaveRemoteUrl={vi.fn()}
			/>,
		);

		const backdrop = screen.getByTestId("node-connection-backdrop");
		expect(backdrop.getAttribute("aria-hidden")).toBe("true");

		fireEvent.keyDown(window, { key: "Escape" });
		expect(onClose).toHaveBeenCalledTimes(1);

		fireEvent.click(backdrop);
		expect(onClose).toHaveBeenCalledTimes(2);
	});

	it("dismisses MeshChatView mobile sidebar on Escape and marks backdrop aria-hidden", () => {
		render(<MeshChatView />);

		expect(screen.queryByTestId("mesh-sidebar-backdrop")).toBeNull();

		const openButton = screen.getByRole("button", {
			name: "Open channels menu",
		});
		fireEvent.click(openButton);

		const backdrop = screen.getByTestId("mesh-sidebar-backdrop");
		expect(backdrop.getAttribute("aria-hidden")).toBe("true");

		fireEvent.keyDown(window, { key: "Escape" });
		expect(screen.queryByTestId("mesh-sidebar-backdrop")).toBeNull();
	});

	it("dismisses AppSidebar mobile drawer on Escape only when open", () => {
		const onCloseMobile = vi.fn();
		const { rerender } = render(
			<AppSidebar
				activeView="chat"
				onSelectView={vi.fn()}
				onOpenSettings={vi.fn()}
				hasTraining={false}
				hasTelecom={false}
				collapsed={false}
				onToggleCollapse={vi.fn()}
				mobileOpen={false}
				onCloseMobile={onCloseMobile}
			/>,
		);

		fireEvent.keyDown(window, { key: "Escape" });
		expect(onCloseMobile).not.toHaveBeenCalled();

		rerender(
			<AppSidebar
				activeView="chat"
				onSelectView={vi.fn()}
				onOpenSettings={vi.fn()}
				hasTraining={false}
				hasTelecom={false}
				collapsed={false}
				onToggleCollapse={vi.fn()}
				mobileOpen={true}
				onCloseMobile={onCloseMobile}
			/>,
		);

		fireEvent.keyDown(window, { key: "Escape" });
		expect(onCloseMobile).toHaveBeenCalledTimes(1);
	});
});
