import { fireEvent, render } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { useEscapeDismiss } from "./useEscapeDismiss";

function TestHarness({
	isOpen,
	onClose,
}: {
	isOpen: boolean;
	onClose: () => void;
}) {
	useEscapeDismiss(isOpen, onClose);
	return <div>{isOpen ? "open" : "closed"}</div>;
}

describe("useEscapeDismiss", () => {
	it("invokes onClose when Escape is pressed while open", () => {
		const onClose = vi.fn();
		render(<TestHarness isOpen={true} onClose={onClose} />);

		fireEvent.keyDown(window, { key: "Escape" });
		expect(onClose).toHaveBeenCalledTimes(1);
	});

	it("does not invoke onClose when closed", () => {
		const onClose = vi.fn();
		render(<TestHarness isOpen={false} onClose={onClose} />);

		fireEvent.keyDown(window, { key: "Escape" });
		expect(onClose).not.toHaveBeenCalled();
	});

	it("ignores non-Escape keys", () => {
		const onClose = vi.fn();
		render(<TestHarness isOpen={true} onClose={onClose} />);

		fireEvent.keyDown(window, { key: "Enter" });
		fireEvent.keyDown(window, { key: " " });
		expect(onClose).not.toHaveBeenCalled();
	});

	it("removes the listener when isOpen transitions to false or unmounts", () => {
		const onClose = vi.fn();
		const { rerender, unmount } = render(
			<TestHarness isOpen={true} onClose={onClose} />,
		);

		rerender(<TestHarness isOpen={false} onClose={onClose} />);
		fireEvent.keyDown(window, { key: "Escape" });
		expect(onClose).not.toHaveBeenCalled();

		rerender(<TestHarness isOpen={true} onClose={onClose} />);
		unmount();
		fireEvent.keyDown(window, { key: "Escape" });
		expect(onClose).not.toHaveBeenCalled();
	});
});
