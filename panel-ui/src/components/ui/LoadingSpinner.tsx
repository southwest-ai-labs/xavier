import { Loader2 } from "lucide-react";

interface LoadingSpinnerProps {
  size?: number;
  className?: string;
}

export function LoadingSpinner({
  size = 16,
  className = "",
  "data-testid": testId = "loading-spinner",
}: LoadingSpinnerProps & { "data-testid"?: string }) {
  return (
    <Loader2
      size={size}
      className={`animate-spin text-[var(--accent)] ${className}`}
      aria-label="Loading..."
      data-testid={testId}
    />
  );
}

export default LoadingSpinner;
