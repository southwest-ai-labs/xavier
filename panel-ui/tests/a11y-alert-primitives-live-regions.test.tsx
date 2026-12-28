import { render, screen, within } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { ErrorToast } from "../src/components/ui/ErrorToast";
import { FormError } from "../src/components/ui/FormError";
import { InlineAlert } from "../src/components/ui/InlineAlert";

describe("Shared alert primitives (InlineAlert & FormError)", () => {
	it("renders InlineAlert variant='error' with role='alert' and assertive live semantics", () => {
		render(<InlineAlert variant="error" message="Sync failed" />);
		const alert = screen.getByRole("alert");
		expect(alert).toHaveTextContent("Sync failed");
		expect(alert).toHaveAttribute("aria-live", "assertive");
		expect(alert).toHaveAttribute("aria-atomic", "true");
	});

	it("renders InlineAlert variant='status' with role='status' and polite live semantics", () => {
		render(<InlineAlert variant="status" message="Magic link sent" />);
		const status = screen.getByRole("status");
		expect(status).toHaveTextContent("Magic link sent");
		expect(status).toHaveAttribute("aria-live", "polite");
		expect(status).toHaveAttribute("aria-atomic", "true");
	});

	it("renders InlineAlert children when message prop is omitted", () => {
		render(<InlineAlert variant="status">Daemon reconnected</InlineAlert>);
		const status = screen.getByRole("status");
		expect(status).toHaveTextContent("Daemon reconnected");
	});

	it("supports persistent live-region mode when message is empty and announces when populated", () => {
		const { rerender } = render(
			<InlineAlert
				variant="error"
				message={null}
				persistent
				data-testid="persistent-alert"
			/>,
		);
		const emptyAlert = screen.getByTestId("persistent-alert");
		expect(emptyAlert).toHaveAttribute("role", "alert");
		expect(emptyAlert).toHaveAttribute("aria-live", "assertive");
		expect(emptyAlert).toHaveClass("sr-only");
		expect(emptyAlert).toBeEmptyDOMElement();

		rerender(
			<InlineAlert
				variant="error"
				message="Request timed out"
				persistent
				data-testid="persistent-alert"
			/>,
		);
		const populated = screen.getByTestId("persistent-alert");
		expect(populated).toHaveTextContent("Request timed out");
		expect(populated).not.toHaveClass("sr-only");
	});

	it("omits non-persistent InlineAlert from DOM when empty", () => {
		const { container } = render(<InlineAlert variant="error" message={null} />);
		expect(container).toBeEmptyDOMElement();
	});

	it("renders FormError with stable id and role='alert'", () => {
		render(<FormError id="email-error" message="Email is invalid" />);
		const alert = screen.getByRole("alert");
		expect(alert).toHaveAttribute("id", "email-error");
		expect(alert).toHaveTextContent("Email is invalid");
		expect(alert).toHaveAttribute("aria-live", "assertive");
		expect(alert).toHaveAttribute("aria-atomic", "true");
	});

	it("supports persistent mode on FormError for aria-describedby targets", () => {
		const { rerender } = render(
			<FormError id="password-error" message={null} persistent />,
		);
		const emptyAlert = screen.getByRole("alert");
		expect(emptyAlert).toHaveAttribute("id", "password-error");
		expect(emptyAlert).toHaveClass("sr-only");

		rerender(
			<FormError id="password-error" message="Password too short" persistent />,
		);
		const populated = screen.getByRole("alert");
		expect(populated).toHaveTextContent("Password too short");
		expect(populated).not.toHaveClass("sr-only");
	});
});

describe("ErrorToast persistent dual-politeness live regions", () => {
	it("keeps both assertive and polite live regions mounted when zero toasts are active", () => {
		render(<ErrorToast />);
		const assertiveRegion = screen.getByTestId("error-toast-assertive-region");
		const politeRegion = screen.getByTestId("error-toast-polite-region");

		expect(assertiveRegion).toBeInTheDocument();
		expect(assertiveRegion).toHaveAttribute("role", "alert");
		expect(assertiveRegion).toHaveAttribute("aria-live", "assertive");

		expect(politeRegion).toBeInTheDocument();
		expect(politeRegion).toHaveAttribute("role", "status");
		expect(politeRegion).toHaveAttribute("aria-live", "polite");
		expect(screen.queryByTestId("error-toast-container")).not.toBeInTheDocument();
	});

	it("routes error/rate-limit to assertive region and success/info to polite region with contextual dismiss labels", () => {
		render(
			<ErrorToast
				structuredToasts={[
					{ id: "e1", message: "Server 500", type: "error" },
					{
						id: "r1",
						message: "Too many requests",
						type: "rate-limit",
						cooldownSeconds: 10,
					},
					{ id: "s1", message: "Settings saved", type: "success" },
					{ id: "i1", message: "Syncing in background", type: "info" },
				]}
			/>,
		);

		const assertiveRegion = screen.getByTestId("error-toast-assertive-region");
		const politeRegion = screen.getByTestId("error-toast-polite-region");

		expect(within(assertiveRegion).getByText("Server 500")).toBeInTheDocument();
		expect(
			within(assertiveRegion).getByText("Too many requests"),
		).toBeInTheDocument();
		expect(
			within(assertiveRegion).queryByText("Settings saved"),
		).not.toBeInTheDocument();
		expect(
			within(assertiveRegion).queryByText("Syncing in background"),
		).not.toBeInTheDocument();

		expect(within(politeRegion).getByText("Settings saved")).toBeInTheDocument();
		expect(
			within(politeRegion).getByText("Syncing in background"),
		).toBeInTheDocument();
		expect(
			within(politeRegion).queryByText("Server 500"),
		).not.toBeInTheDocument();

		for (const item of screen.getAllByTestId("error-toast-item")) {
			expect(item).toHaveAttribute("aria-atomic", "true");
		}

		expect(
			within(assertiveRegion).getByRole("button", { name: "Dismiss error" }),
		).toBeInTheDocument();
		expect(
			within(assertiveRegion).getByRole("button", {
				name: "Dismiss rate limit notice",
			}),
		).toBeInTheDocument();
		expect(
			within(politeRegion).getAllByRole("button", {
				name: "Dismiss notification",
			}),
		).toHaveLength(2);
		expect(
			within(politeRegion).queryByRole("button", { name: "Dismiss error" }),
		).not.toBeInTheDocument();
	});
});
