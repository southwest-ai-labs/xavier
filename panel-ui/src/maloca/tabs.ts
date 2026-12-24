import { LayoutDashboard, Globe, ListTodo, Landmark, MessageSquare, Brain, ShoppingBag, Images, Map, FileCode } from "lucide-react";
import React from "react";

export type MalocaTabId =
  | "overview"
  | "marketplace"
  | "media"
  | "registry"
  | "governance"
  | "support"
  | "backlog"
  | "challenges"
  | "models"
  | "introspection"
  | "roadmap"
  | "explain";

export interface TabConfig {
  id: MalocaTabId;
  label: string;
  icon: React.ElementType;
  description: string;
}

export const TABS: TabConfig[] = [
  {
    id: "overview",
    label: "Hub Overview",
    icon: LayoutDashboard,
    description: "Maloca ops workspace host & primary node status.",
  },
  {
    id: "marketplace",
    label: "Marketplace",
    icon: ShoppingBag,
    description: "Data catalogue, seller console, receipts and node consent.",
  },
  {
    id: "media",
    label: "Compartir",
    icon: Images,
    description: "Fotos y videos que solo se abren en Xavier.",
  },
  {
    id: "registry",
    label: "Mesh Registry",
    icon: Globe,
    description: "Distributed P2P node directory and ecosystem topology.",
  },
  {
    id: "governance",
    label: "DAO Governance",
    icon: Landmark,
    description: "Network parameters, council voting, and consensus proposals.",
  },
  {
    id: "support",
    label: "Support Desk",
    icon: MessageSquare,
    description: "Active community support tickets and incident tracking.",
  },
  {
    id: "backlog",
    label: "Global Backlog",
    icon: ListTodo,
    description: "Unified cross-node task queue & work-item scheduling.",
  },
  {
    id: "introspection",
    label: "Introspection",
    icon: Brain,
    description: "Guided human reflection sessions on detected challenges.",
  },
  {
    id: "roadmap",
    label: "Roadmap",
    icon: Map,
    description: "Feature progress grouped by wave, with unscheduled work.",
  },
  {
    id: "explain",
    label: "Explain",
    icon: FileCode,
    description: "Explain a code fragment with cited evidence.",
  },
];
