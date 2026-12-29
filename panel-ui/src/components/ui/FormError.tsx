import type React from "react";
import { InlineAlert, type InlineAlertProps } from "./InlineAlert";

export interface FormErrorProps
	extends Omit<InlineAlertProps, "variant" | "id"> {
	/**
	 * Stable element ID referenced by errored form inputs via `aria-describedby`
	 * (WCAG 2.2 SC 3.3.1, Techniques G83 and ARIA19).
	 */
	id: string;
}

const DEFAULT_FORM_ERROR_CLASS =
	"text-red-500 text-[10px] uppercase tracking-widest bg-red-500/10 border border-red-500/20 p-2 rounded-lg";

export const FormError: React.FC<FormErrorProps> = ({
	id,
	className,
	...rest
}) => {
	return (
		<InlineAlert
			{...rest}
			id={id}
			variant="error"
			className={className ?? DEFAULT_FORM_ERROR_CLASS}
		/>
	);
};

export default FormError;
