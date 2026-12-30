import type { Card, Group, TagValues } from "./model";

export const defaultFrameTransform = { scale: 100, offsetX: 0, offsetY: 0 } as const;

/** Orders cards by manual position, creation time and identity for deterministic ties. */
export function compareCardsByOrder(left: Card, right: Card): number {
  return left.sortOrder - right.sortOrder || left.createdAt - right.createdAt || left.id.localeCompare(right.id);
}

/** Gives each portrait its own editable frame transform. */
function createAvatarDraft(): Card["userAvatar"] {
  return { avatarUri: null, avatarSourceUri: null, avatarFrameUri: null, avatarFrameTransform: { ...defaultFrameTransform } };
}

/** Initializes an explicit new-character form using the canonical schema's creation values. */
export function createCharacterDraft(): Card {
  return {
    id: "", name: "", description: "", characterSetting: "", openingStatement: "",
    otherContentChat: "", otherContentVoice: "", ...createAvatarDraft(), attachedTagIds: [],
    userName: "", userAvatar: createAvatarDraft(),
    advancedCustomPrompt: "", marks: "", chatModelBindingMode: "FOLLOW_GLOBAL", chatModelId: null, chatProviderId: null,
    ttsConfigId: null, themeConfigId: null, memoryBindingMode: "CHARACTER", sharedMemoryId: null, sharedMemoryMounts: [],
    memoryRecallEnabled: true,
    toolAccessConfig: { enabled: false, allowedBuiltinTools: [], allowedPackages: [], allowedSkills: [], allowedMcpServers: [] },
    sortOrder: 0, createdAt: 0, updatedAt: 0,
  };
}

/** Initializes an explicit new-group form before the host assigns its identity and timestamps. */
export function createGroupDraft(): Group {
  return { id: "", name: "", description: "", avatarUri: null, members: [], themeConfigId: null, createdAt: 0, updatedAt: 0 };
}

/** Initializes editable fields for an intentional newly created prompt tag. */
export function createTagDraft(): TagValues {
  return { name: "", description: "", promptContent: "", tagType: "CUSTOM" };
}

/** Reads old or imported cards once, using the same defaults as a new card. */
export function readCharacter(value: unknown, id = ""): Card {
  if (value === null || typeof value !== "object" || Array.isArray(value)) throw new Error("角色卡必须是对象");
  const source = value as Record<string, unknown>, defaults = createCharacterDraft();
  const card = { ...source } as unknown as Card;
  for (const [field, fallback] of Object.entries(defaults)) {
    const supplied = source[field];
    const valid = fallback === null ? typeof supplied === "string"
      : Array.isArray(fallback) ? Array.isArray(supplied)
      : supplied !== null && typeof supplied === typeof fallback;
    Object.assign(card, { [field]: valid ? supplied : fallback });
  }
  const mergeTransform = (value: unknown) => {
    const source = value !== null && typeof value === "object" ? value as Record<string, unknown> : {};
    return {
      scale: typeof source.scale === "number" ? source.scale : defaultFrameTransform.scale,
      offsetX: typeof source.offsetX === "number" ? source.offsetX : defaultFrameTransform.offsetX,
      offsetY: typeof source.offsetY === "number" ? source.offsetY : defaultFrameTransform.offsetY,
    };
  };
  const userSource = source.userAvatar !== null && typeof source.userAvatar === "object"
    ? source.userAvatar as Record<string, unknown> : {};
  const userString = (key: string): string | null => {
    const value = userSource[key];
    return typeof value === "string" && value.trim() !== "" ? value : null;
  };
  card.userAvatar = {
    avatarUri: userString("avatarUri"), avatarSourceUri: userString("avatarSourceUri"),
    avatarFrameUri: userString("avatarFrameUri"), avatarFrameTransform: mergeTransform(userSource.avatarFrameTransform),
  };
  card.avatarFrameTransform = mergeTransform(card.avatarFrameTransform);
  for (const { scale, offsetX, offsetY } of [card.avatarFrameTransform, card.userAvatar.avatarFrameTransform]) {
    if (!Number.isInteger(scale) || scale < 50 || scale > 200
      || !Number.isInteger(offsetX) || Math.abs(offsetX) > 50 || !Number.isInteger(offsetY) || Math.abs(offsetY) > 50)
      throw new Error("头像框缩放或偏移超出范围");
  }
  card.id = typeof source.id === "string" ? source.id : id;
  if (card.themeConfigId?.trim() === "") card.themeConfigId = null;
  card.attachedTagIds = card.attachedTagIds.filter((tag): tag is string => typeof tag === "string");
  if (card.memoryBindingMode !== "SHARED") card.memoryBindingMode = "CHARACTER";
  for (const field of ["createdAt", "updatedAt", "sortOrder"] as const) {
    const timestamp = typeof source[field] === "string" ? Number(source[field]) : source[field];
    card[field] = typeof timestamp === "number" && Number.isSafeInteger(timestamp) && timestamp >= 0 ? timestamp : 0;
  }
  const policy = card.toolAccessConfig;
  card.toolAccessConfig = { ...defaults.toolAccessConfig };
  card.toolAccessConfig.enabled = policy.enabled === true;
  for (const field of ["allowedBuiltinTools", "allowedPackages", "allowedSkills", "allowedMcpServers"] as const)
    card.toolAccessConfig[field] = Array.isArray(policy[field]) ? policy[field].filter(item => typeof item === "string") : [];
  card.sharedMemoryMounts = card.sharedMemoryMounts
    .filter(mount => mount !== null && typeof mount === "object" && typeof mount.sharedMemoryId === "string" && mount.sharedMemoryId.trim() !== "")
    .map(mount => ({ sharedMemoryId: mount.sharedMemoryId, readable: mount.readable === true, writable: mount.writable === true }));
  return card;
}
