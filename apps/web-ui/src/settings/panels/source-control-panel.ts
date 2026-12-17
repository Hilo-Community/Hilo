import { card, row } from "../controls.js";

// Facts, not switches: crates/host-core/src/checkpoint/mod.rs (what is recorded) and
// commands/agent/session_start.rs (`provision_at`, `TaskFiles`: where copies live and when they go).
const GROUPS = [
  [
    "Agent Worktrees",
    [
      [
        "location",
        "Location",
        "Agents work on a copy kept in Hilo's data folder, outside your project.",
      ],
      [
        "contents",
        "What Is Copied",
        "Your project as you see it, with unsaved edits. Untracked files ignored by .gitignore are left out.",
      ],
      ["cleanup", "Cleanup", "The copy is removed when the agent session ends."],
    ],
  ],
  [
    "Your Repository",
    [
      [
        "checkpoints",
        "Checkpoints",
        "Hilo records them under refs/hilo/checkpoints. Your HEAD, branch, index and git log do not change.",
      ],
      ["hooks", "Git Hooks", "Creating a checkpoint runs no hooks, filters or other programs."],
      [
        "publishing",
        "Commits and Pull Requests",
        "Hilo does not create commits, branches or pull requests.",
      ],
    ],
  ],
] as const;

/** What Hilo does with Git today. */
export class SourceControlPanel {
  readonly element: HTMLElement;

  constructor(doc: Document) {
    this.element = doc.createElement("section");
    this.element.className = "hilo-general";
    this.element.setAttribute("aria-label", "Source Control");
    const title = doc.createElement("h2");
    title.textContent = "Source Control";
    this.element.append(title);
    for (const [name, rows] of GROUPS) {
      const heading = doc.createElement("h3");
      heading.textContent = name;
      this.element.append(
        heading,
        card(doc, ...rows.map(([id, label, about]) => row(doc, `git-${id}`, label, about))),
      );
    }
  }

  destroy(): void {
    this.element.remove();
  }
}
