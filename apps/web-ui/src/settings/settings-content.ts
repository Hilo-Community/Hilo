/** Categories of the Settings sidebar. Each group is a heading inside its category. */
export const SETTINGS_SECTIONS = [
  {
    id: "general",
    label: "General",
    groups: ["Mode"],
    keywords:
      "general mode create learn develop infrastructure data startup tips window restoration agents notifications warning menu bar sound privacy keys keyring local",
  },
  {
    id: "appearance",
    label: "Appearance",
    groups: ["Theme"],
    keywords:
      "appearance theme dark light system color colors palette tool density chat width code wrap diff typography zoom font size family smoothing high contrast reduce motion animations confetti fun",
  },
  {
    id: "agents",
    label: "Agents",
    groups: ["Conversation"],
    keywords:
      "agents conversation submit enter newline messages queue interrupt execution approvals sandbox commands network permissions ai completion local chat local acp ollama runtime install pull remove delete model qwen qwen3 netguard hilo-netguard suggestions privacy offline",
  },
  {
    id: "code",
    label: "Code Intelligence",
    groups: ["Tab"],
    keywords: "code intelligence tab suggestions partial accept comments ignored files index lsp",
  },
  {
    id: "terminal",
    label: "Terminal",
    groups: ["Terminal"],
    keywords: "terminal shell font size cursor blink style scrollback history",
  },
  {
    id: "shortcuts",
    label: "Keyboard Shortcuts",
    groups: ["Shortcuts"],
    keywords: "keyboard shortcuts keys bindings hotkeys",
  },
  {
    id: "source-control",
    label: "Source Control",
    groups: ["Git"],
    keywords:
      "source control git worktree checkpoints hooks commits branches pull requests cleanup",
  },
  {
    id: "cloud",
    label: "Cloud",
    groups: ["Account"],
    keywords:
      "publish deployment security output folder server domain sign in session token judge rollback pages",
  },
  {
    id: "external-agents",
    label: "External Agents",
    groups: ["ACP Registry"],
    keywords: "acp registry agents install update remove account api key token offline provider",
  },
] as const;
export type SettingsSectionId = (typeof SETTINGS_SECTIONS)[number]["id"];
