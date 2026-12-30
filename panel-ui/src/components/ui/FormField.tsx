import React, { useId } from "react";

export interface FormFieldProps {
	label: React.ReactNode;
	id?: string;
	srOnlyLabel?: boolean;
	className?: string;
	labelClassName?: string;
	labelTrailing?: React.ReactNode;
	labelRowClassName?: string;
	children: React.ReactNode | ((id: string) => React.ReactNode);
}

/** Shared accessible form field primitive associating `<label htmlFor>` with its control via `useId()`. */
export const FormField: React.FC<FormFieldProps> = ({
	label, id, srOnlyLabel = false, className, labelClassName, labelTrailing, labelRowClassName, children,
}) => {
	const generatedId = useId();
	const fieldId = id ?? generatedId;
	const resolvedLabelClass = srOnlyLabel ? `sr-only${labelClassName ? ` ${labelClassName}` : ""}` : labelClassName;
	const labelEl = <label htmlFor={fieldId} className={resolvedLabelClass}>{label}</label>;
	const control =
		typeof children === "function"
			? children(fieldId)
			: React.isValidElement<{ id?: string }>(children) && children.props.id === undefined
				? React.cloneElement(children, { id: fieldId })
				: children;

	return (
		<div className={className}>
			{labelTrailing !== undefined ? (
				<div className={labelRowClassName ?? "flex items-center justify-between gap-2"}>
					{labelEl}
					{labelTrailing}
				</div>
			) : (
				labelEl
			)}
			{control}
		</div>
	);
};

export default FormField;
