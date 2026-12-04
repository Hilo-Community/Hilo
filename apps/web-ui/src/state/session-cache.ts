import { HILO_STATE_META } from "@hilo/protocol-types";
import type { CockpitChatTab } from "../stores/types.js";

/** Upgrade old JSON sessions once; live stores never infer kind from a model label. */
export function restoreCachedSession(value: unknown): CockpitChatTab {
  if (!value || typeof value !== "object") throw new Error("Invalid cached session");
  const legacy = value as Record<string, unknown>;
  if (
    typeof legacy.chatId !== "string" ||
    typeof legacy.title !== "string" ||
    typeof legacy.validationState !== "string" ||
    !Object.hasOwn(HILO_STATE_META, legacy.validationState)
  ) {
    throw new Error("Invalid cached session identity");
  }
  const common = {
    chatId: legacy.chatId,
    title: legacy.title,
    validationState: legacy.validationState as CockpitChatTab["validationState"],
    ...(typeof legacy.targetDocumentId === "string"
      ? { targetDocumentId: legacy.targetDocumentId }
      : {}),
    ...(typeof legacy.targetDocumentContent === "string"
      ? { targetDocumentContent: legacy.targetDocumentContent }
      : {}),
    ...(typeof legacy.previewUrl === "string" ? { previewUrl: legacy.previewUrl } : {}),
    ...(typeof legacy.lastActiveAt === "number" && Number.isFinite(legacy.lastActiveAt)
      ? { lastActiveAt: legacy.lastActiveAt }
      : {}),
  };
  if (legacy.kind === "terminal" || (legacy.kind === undefined && legacy.modelName === "Shell")) {
    return { ...common, kind: "terminal" };
  }
  if (legacy.kind !== undefined && legacy.kind !== "agent")
    throw new Error("Unsupported cached session kind");
  if (typeof legacy.modelName !== "string" || legacy.modelName.length === 0)
    throw new Error("Agent session requires a model");
  const status = legacy.agentExecutionStatus;
  return {
    ...common,
    kind: "agent",
    ...(typeof legacy.agentId === "string" && legacy.agentId
      ? {
          agentId: legacy.agentId,
          agentName: typeof legacy.agentName === "string" ? legacy.agentName : legacy.title,
        }
      : {}),
    modelName: legacy.modelName,
    ...(typeof legacy.agentTitle === "string" && legacy.agentTitle.length <= 200
      ? { agentTitle: legacy.agentTitle }
      : {}),
    ...(typeof legacy.cwd === "string" && legacy.cwd ? { cwd: legacy.cwd } : {}),
    ...(typeof legacy.createdAt === "number" && Number.isFinite(legacy.createdAt)
      ? { createdAt: legacy.createdAt }
      : {}),
    ...(legacy.panelHidden === true ? { panelHidden: true } : {}),
    ...(status === "Idle" || status === "Running" || status === "QueuedSequential"
      ? { agentExecutionStatus: status }
      : {}),
  };
}
