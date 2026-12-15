import { UI_STRINGS } from "../ui/ui-strings.js";
import { diffLines } from "./diff.js";
import type { ReconcilableIntent, ReconciliationResolution, RestoredProposalSet } from "./store.js";
import { CardView, diffView } from "./tool-card-view.js";
import { isWorktreePath } from "./tool-details.js";

export interface RecoveryActions {
  readonly openLocation: (path: string, line: number) => void;
  readonly verifyProposal: (setId: string) => void;
  readonly dismissProposal: (setId: string) => void;
  readonly reconcileIntent: (
    taskId: string,
    idempotencyKey: string,
    resolution: ReconciliationResolution,
  ) => void;
}

function el<K extends keyof HTMLElementTagNameMap>(
  doc: Document,
  tag: K,
  className: string,
  text?: string,
): HTMLElementTagNameMap[K] {
  const node = doc.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

/**
 * Renders dormant restored `ProposedEdit` batches and `ToolBroker` intents awaiting human
 * reconciliation (`LOT 14-D`) inside the isolated AgentPanel DOM without touching CodeMirror 6.
 */
export class RecoveryView {
  readonly element: HTMLElement;
  private signature = "";

  constructor(private readonly doc: Document) {
    this.element = el(doc, "div", "hilo-agent-recovery");
    this.element.hidden = true;
  }

  render(
    proposals: readonly RestoredProposalSet[],
    intents: readonly ReconcilableIntent[],
    button: (label: string, click: () => void, className?: string) => HTMLButtonElement,
    actions: RecoveryActions,
  ): void {
    const visibleProposals = proposals.filter((item) => item.state !== "dismissed");
    const nextSignature = JSON.stringify({ proposals: visibleProposals, intents });
    if (nextSignature === this.signature) return;
    this.signature = nextSignature;

    if (!visibleProposals.length && !intents.length) {
      this.element.replaceChildren();
      this.element.hidden = true;
      return;
    }

    const cards: HTMLElement[] = [];
    for (const intent of intents) {
      cards.push(this.renderIntentCard(intent, button, actions));
    }
    for (const proposal of visibleProposals) {
      cards.push(this.renderProposalCard(proposal, button, actions));
    }
    this.element.replaceChildren(...cards);
    this.element.hidden = false;
  }

  private renderProposalCard(
    proposal: RestoredProposalSet,
    button: (label: string, click: () => void, className?: string) => HTMLButtonElement,
    actions: RecoveryActions,
  ): HTMLElement {
    const stale = proposal.state === "staleBaseMismatch";
    const view = new CardView(this.doc);
    view.element.classList.add("hilo-agent-recovery-card");
    view.element.dataset.proposalState = proposal.state;

    const note = el(
      this.doc,
      "p",
      "hilo-agent-card-note",
      stale ? UI_STRINGS.agent.staleBaseNote : UI_STRINGS.agent.dormantProposalNote,
    );
    view.body.append(note);

    if (stale && proposal.mismatch) {
      const details = el(
        this.doc,
        "p",
        "hilo-agent-card-note",
        `${proposal.mismatch.path}: expected ${proposal.mismatch.expectedBlake3.slice(0, 12)}, got ${proposal.mismatch.actualBlake3.slice(0, 12)} (${proposal.mismatch.reason})`,
      );
      view.body.append(details);
    }

    for (const edit of proposal.edits) {
      if (isWorktreePath(edit.path)) {
        const open = button(
          edit.path,
          () => actions.openLocation(edit.path, 1),
          "hilo-agent-location",
        );
        open.title = `${UI_STRINGS.agent.baseRevision}: ${edit.baseContentHash}`;
        view.body.append(open);
      }
      const lines = diffLines(edit.oldText, edit.newText);
      view.body.append(
        diffView(this.doc, lines, edit.path, {
          oldText: edit.oldText,
          newText: edit.newText,
        }),
      );
    }

    const row = el(this.doc, "div", "hilo-agent-permission-actions");
    if (!stale) {
      row.append(
        button(UI_STRINGS.agent.verifyWithJudge, () => actions.verifyProposal(proposal.setId)),
      );
    }
    row.append(
      button(UI_STRINGS.agent.dismissProposal, () => actions.dismissProposal(proposal.setId)),
    );
    view.body.append(row);

    const target = proposal.edits[0]?.path ?? proposal.setId;
    view.update(
      "edit",
      stale ? "failed" : "pending",
      stale ? UI_STRINGS.agent.staleBaseTitle : UI_STRINGS.agent.dormantProposalTitle,
      target,
      true,
      true,
    );
    return view.element;
  }

  private renderIntentCard(
    intent: ReconcilableIntent,
    button: (label: string, click: () => void, className?: string) => HTMLButtonElement,
    actions: RecoveryActions,
  ): HTMLElement {
    const view = new CardView(this.doc);
    view.element.classList.add("hilo-agent-reconcile-card");
    view.element.dataset.intentState = intent.state;

    view.body.append(el(this.doc, "p", "hilo-agent-card-note", UI_STRINGS.agent.reconcileNote));
    if (intent.request) {
      view.body.append(el(this.doc, "p", "hilo-agent-card-note", intent.request));
    }
    const budgetParts = [
      `${intent.reservedToolCalls} call(s)`,
      intent.reservedTokens ? `${intent.reservedTokens} tok` : "",
      intent.reservedCpuMs ? `${intent.reservedCpuMs} ms CPU` : "",
      intent.reservedCostUsdMicros ? `${intent.reservedCostUsdMicros} µ$` : "",
    ].filter(Boolean);
    view.body.append(
      el(
        this.doc,
        "p",
        "hilo-agent-card-note",
        `Task ${intent.taskId} · Key ${intent.idempotencyKey} · Reserved: ${budgetParts.join(", ")}`,
      ),
    );

    const row = el(this.doc, "div", "hilo-agent-permission-actions");
    row.append(
      button(UI_STRINGS.agent.reconcileCompleted, () =>
        actions.reconcileIntent(intent.taskId, intent.idempotencyKey, "reconciledCompleted"),
      ),
      button(UI_STRINGS.agent.reconcileAborted, () =>
        actions.reconcileIntent(intent.taskId, intent.idempotencyKey, "reconciledAborted"),
      ),
    );
    view.body.append(row);

    view.update(
      "execute",
      "pending",
      UI_STRINGS.agent.reconcileTitle,
      intent.toolName || intent.idempotencyKey,
      true,
      true,
    );
    return view.element;
  }
}
