import React, { useId } from "react";

export interface FormFieldProps {
	/**
	 * Visible or screen-reader-only label text (or inline icon + text).
	 */
	label: React.ReactNode;
	/**
	 * Optional explicit ID override. When omitted, React `useId()` generates
	 * a deterministic unique ID shared by `<label htmlFor>` and the control.
	 */
	id?: string;
	/**
	 * Visually hides the `<label>` with `sr-only` while preserving a persistent
	 * programmatic name for assistive technologies.
	 */
	srOnlyLabel?: boolean;
	/**
	 * Optional className for the outer wrapper container.
	 */
	className?: string;
	/**
	 * Optional className for the `<label>` element.
	 */
	labelClassName?: string;
	/**
	 * Optional trailing content rendered on the same row as the label
	 * (e.g. a live range percentage readout).
	 */
	labelTrailing?: React.ReactNode;
	/**
	 * Optional className for the flex header row when `labelTrailing` is used.
	 */
	labelRowClassName?: string;
	/**
	 * Either a render function receiving the resolved field `id`, or a React
	 * element (if a single element without an explicit `id`, `id` is injected).
	 */
	children: React.ReactNode | ((id: string) => React.ReactNode);
}

/**
 * Shared accessible form field primitive that associates a `<label htmlFor>`
 * with its form control using React `useId()` (WCAG 2.2 SC 1.3.1, 3.3.2, 4.1.2 / H44).
 */
export const FormField: React.FC<FormFieldProps> = ({
	label,
	id,
	srOnlyLabel = false,
	className,
	labelClassName,
	labelTrailing,
	labelRowClassName,
	children,
}) => {
	const generatedId = useId();
	const fieldId = id ?? generatedId;

	const resolvedLabelClassName = srOnlyLabel
		? `sr-only${labelClassName ? ` ${labelClassName}` : ""}`
		: labelClassName;

	const labelElement = (
		<label htmlFor={fieldId} className={resolvedLabelClassName}>
			{label}
		</label>
	);

	let renderedControl: React.ReactNode;
	if (typeof children === "function") {
		renderedControl = children(fieldId);
	} else if (React.isValidElement<{ id?: string }>(children)) {
		renderedControl =
			children.props.id !== undefined
				? children
				: React.cloneElement(children, { id: fieldId });
	} else {
		renderedControl = children;
	}

	return (
		<div className={className}>
			{labelTrailing !== undefined ? (
				<div
					className={
						labelRowClassName ?? "flex items-center justify-between gap-2"
					}
				>
					{labelElement}
					{labelTrailing}
				</div>
			) : (
				labelElement
			)}
			{renderedControl}
		</div>
	);
};

export default FormField;
