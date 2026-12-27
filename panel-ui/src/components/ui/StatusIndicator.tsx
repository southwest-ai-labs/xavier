import {
  AlertTriangle,
  CheckCircle2,
  Info,
  type LucideIcon,
  MinusCircle,
  XCircle,
} from "lucide-react";

export type StatusVariant =
  | "online"
  | "running"
  | "healthy"
  | "connected"
  | "active"
  | "degraded"
  | "warning"
  | "offline"
  | "error"
  | "standby"
  | "info";

export type StatusSize = "xs" | "sm" | "md";

interface VariantConfig {
  icon: LucideIcon;
  defaultLabel: string;
  colorClass: string;
  pulseClass: string;
}

export const STATUS_VARIANT_CONFIG: Record<StatusVariant, VariantConfig> = {
  online: {
    icon: CheckCircle2,
    defaultLabel: "Online",
    colorClass: "text-emerald-600 dark:text-emerald-400",
    pulseClass: "bg-emerald-500/40",
  },
  running: {
    icon: CheckCircle2,
    defaultLabel: "Running",
    colorClass: "text-emerald-600 dark:text-emerald-400",
    pulseClass: "bg-emerald-500/40",
  },
  healthy: {
    icon: CheckCircle2,
    defaultLabel: "Healthy",
    colorClass: "text-emerald-600 dark:text-emerald-400",
    pulseClass: "bg-emerald-500/40",
  },
  connected: {
    icon: CheckCircle2,
    defaultLabel: "Connected",
    colorClass: "text-emerald-600 dark:text-emerald-400",
    pulseClass: "bg-emerald-500/40",
  },
  active: {
    icon: CheckCircle2,
    defaultLabel: "Active",
    colorClass: "text-emerald-600 dark:text-emerald-400",
    pulseClass: "bg-emerald-500/40",
  },
  degraded: {
    icon: AlertTriangle,
    defaultLabel: "Degraded",
    colorClass: "text-amber-600 dark:text-amber-400",
    pulseClass: "bg-amber-500/40",
  },
  warning: {
    icon: AlertTriangle,
    defaultLabel: "Warning",
    colorClass: "text-amber-600 dark:text-amber-400",
    pulseClass: "bg-amber-500/40",
  },
  offline: {
    icon: MinusCircle,
    defaultLabel: "Offline",
    colorClass: "text-rose-600 dark:text-rose-400",
    pulseClass: "bg-rose-500/40",
  },
  error: {
    icon: XCircle,
    defaultLabel: "Error",
    colorClass: "text-rose-600 dark:text-rose-400",
    pulseClass: "bg-rose-500/40",
  },
  standby: {
    icon: MinusCircle,
    defaultLabel: "Standby",
    colorClass: "text-slate-600 dark:text-slate-400",
    pulseClass: "bg-slate-500/40",
  },
  info: {
    icon: Info,
    defaultLabel: "Info",
    colorClass: "text-cyan-600 dark:text-cyan-400",
    pulseClass: "bg-cyan-500/40",
  },
};

const SIZE_CLASSES: Record<
  StatusSize,
  { icon: string; text: string; gap: string }
> = {
  xs: { icon: "w-3 h-3", text: "text-[10px]", gap: "gap-1" },
  sm: { icon: "w-3.5 h-3.5", text: "text-xs", gap: "gap-1.5" },
  md: { icon: "w-4 h-4", text: "text-sm", gap: "gap-2" },
};

export interface StatusIndicatorProps {
  status: StatusVariant;
  label?: string;
  showLabel?: boolean;
  size?: StatusSize;
  pulse?: boolean;
  className?: string;
  "data-testid"?: string;
}

export function StatusIndicator({
  status,
  label,
  showLabel = true,
  size = "sm",
  pulse = false,
  className = "",
  "data-testid": testId = "status-indicator",
}: StatusIndicatorProps) {
  const config = STATUS_VARIANT_CONFIG[status];
  const sizeConfig = SIZE_CLASSES[size];
  const Icon = config.icon;
  const resolvedLabel = label ?? config.defaultLabel;

  return (
    <span
      data-testid={testId}
      data-status={status}
      className={`inline-flex items-center ${showLabel ? sizeConfig.gap : ""} font-medium leading-none ${config.colorClass} ${className}`.trim()}
    >
      <span className="relative inline-flex items-center justify-center shrink-0">
        {pulse && (
          <span
            aria-hidden="true"
            className={`absolute inset-0 rounded-full animate-ping opacity-75 ${config.pulseClass}`}
          />
        )}
        <Icon
          aria-hidden="true"
          className={`${sizeConfig.icon} relative shrink-0`}
        />
      </span>
      {showLabel ? (
        <span className={sizeConfig.text}>{resolvedLabel}</span>
      ) : (
        <span className="sr-only">{resolvedLabel}</span>
      )}
    </span>
  );
}

export default StatusIndicator;
