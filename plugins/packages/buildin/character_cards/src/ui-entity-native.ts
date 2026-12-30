import type { ComposeDslContext, ComposeNode } from "../../../../types/v201/compose-dsl";
import type { ToolPkg as ToolPkgTypes } from "../../../../types/v201/toolpkg";
import type { Card, Group, Snapshot, Request, RequestOutput, ToolAccessConfig, TagEdit, TagChanges } from "./model";
import type { ThemeChoice } from "./selection-application";
import type { UiPresentation, UiScreenSession } from "./ui-contributions";
import { createUiScreenSession } from "./ui-contributions";
import { createCharacterDraft, createGroupDraft, defaultFrameTransform } from "./drafts";
import { MAX_AVATAR_BYTES, readAvatarImport, saveAvatar } from "./image-source";
import { avatarFrames, avatarSource } from "./character-avatar";
import { memorySlider } from "./ui-memory-controls";
import { renderEntityPreview } from "./ui-entity-preview";
import { characterModelBindingMode, characterModelBindingStatus, sameCharacterModelBinding } from "./model-binding";
import { groupPortrait, renderGroupAvatar } from "./group-avatar";
import { text, format } from "./lang.js";

interface ExpandedField { key: string; label: string; value: string; apply: (value: string) => void }
interface NativePicker { title: string; key: string; value: string | null; choices: readonly { id: string; label: string; subtitle?: string }[]; apply: (id: string | null) => void; query: string }
interface EntityState {
  snapshot: Snapshot | null; card: Card | null; group: Group | null;
  editing: boolean; tab: number; previewConfigurationExpanded: boolean; loading: boolean; busy: boolean; error: string;
  fullscreen: boolean; deleting: boolean; finished: boolean;
  tags: TagEdit[]; tagChanges: TagChanges; tagDraft: TagEdit | null; tagDeleting: boolean; nextTag: number;
  expanded: ExpandedField | null; picker: NativePicker | null; tagManaging: boolean; toolDraft: ToolAccessConfig | null; toolTab: number; toolQuery: string; exporting: boolean; exportContent: string; exportName: string;
  avatar: string | null; framePaths: Record<string, string>; themes: ThemeChoice[] | null; themeError: string;
}
/** Copies complete persisted records without introducing another storage contract. */
function copy<T>(value: T): T { return JSON.parse(JSON.stringify(value)) as T; }
/** Returns the generic host JSON contract, not a browser completion acknowledgement. */
function resultJson(value: ReturnType<UiScreenSession["cancelScreen"]> | Awaited<ReturnType<UiScreenSession["completeScreen"]>>): ToolPkgTypes.JsonValue { return JSON.parse(JSON.stringify(value)) as ToolPkgTypes.JsonValue; }
/** Dispatches the same finite request handler used by the management editor. */
function request<R extends Request>(input: R): Promise<RequestOutput<R>> { return ToolPkg.ipc.call<R, RequestOutput<R>>("character-memory.request", input, { targetRuntime: "main" }); }

export type NativeEntityInput = { mode: "preview" | "edit"; entity: "card" | "group"; id: string } | { mode: "create"; entity: "card" | "group"; id: "" };
export interface ManagedEntityRequest { requestId: string; input: NativeEntityInput }
interface EntityLifecycle {
  assertOwner(): void;
  complete(operation?: "saved" | "deleted", id?: string): Promise<ToolPkgTypes.JsonValue>;
  cancel(): ToolPkgTypes.JsonValue;
}
/** External presentations and management share this one plugin-owned renderer. */
export function renderEntityScreen(ctx: ComposeDslContext, presentation: UiPresentation): ComposeNode {
  const owner = ctx.useRef("entity-presentation-owner", JSON.stringify(presentation));
  const session = ctx.useRef<UiScreenSession | null>("entity-presentation-session", null);
  if (session.current === null) session.current = createUiScreenSession(presentation);
  const current = session.current.currentScreen(), screenSession = session.current;
  if (current.input.mode !== "preview" && current.input.mode !== "edit") throw new Error("Native entity screen requires a preview or edit presentation");
  const input = current.input;
  return renderNativeEntity(ctx, input, {
    assertOwner() {
      const [actual] = ctx.useState<UiPresentation | null>("presentation", null);
      if (owner.current !== JSON.stringify(actual)) throw new Error("Native entity presentation cannot change its owning request");
    },
    async complete(operation) {
      return resultJson(input.mode === "preview"
        ? await screenSession.completeScreen({ mode: "preview", entity: input.entity, id: input.id })
        : await screenSession.completeScreen({ mode: "edit", entity: input.entity, id: input.id, operation: operation! }));
    },
    cancel: () => resultJson(screenSession.cancelScreen()),
  });
}
/** Local management dialogs do not fabricate a host presentation request/result. */
export function renderManagedEntityScreen(ctx: ComposeDslContext, pending: ManagedEntityRequest, finish: (result: { operation: "saved" | "deleted"; id: string } | null) => void): ComposeNode {
  const assertOwner = (): void => {
    const [active] = ctx.useState<ManagedEntityRequest | null>("managed-entity", null);
    if (active?.requestId !== pending.requestId) throw new Error("Native management entity request is no longer active");
  };
  return renderNativeEntity(ctx, pending.input, {
    assertOwner,
    async complete(operation, id) { assertOwner(); finish(operation === undefined ? null : { operation, id: id ?? pending.input.id }); return null; },
    cancel() { assertOwner(); finish(null); return null; },
  }, "managed-entity:" + pending.requestId + ":");
}
/** No HTML resource, WebView, or browser-owned character dialog. */
function renderNativeEntity(ctx: ComposeDslContext, input: NativeEntityInput, lifecycle: EntityLifecycle, statePrefix = ""): ComposeNode {
  const [state, setState] = ctx.useState<EntityState>(statePrefix + "native-entity-state", {
    snapshot: null, card: null, group: null, editing: input.mode !== "preview", tab: 0,
    previewConfigurationExpanded: false, loading: true, busy: false, error: "", fullscreen: false, deleting: false, finished: false,
    tags: [], tagChanges: { created: [], updated: [], deleted: [] }, tagDraft: null, tagDeleting: false, nextTag: 0,
    expanded: null, picker: null, tagManaging: false, toolDraft: null, toolTab: 0, toolQuery: "", exporting: false, exportContent: "", exportName: "",
    avatar: null, framePaths: {}, themes: null, themeError: "",
  });
  const live = ctx.useRef(statePrefix + "native-entity-live", state); live.current = state;
  const assertOwner = lifecycle.assertOwner;
  assertOwner();
  function update(patch: Partial<EntityState>): void { live.current = { ...live.current, ...patch }; setState(live.current); }
  /** Serializes mutations and retains failures in the same native surface. */
  async function act(operation: () => Promise<ToolPkgTypes.JsonValue | void>): Promise<ToolPkgTypes.JsonValue> {
    assertOwner(); if (live.current.busy || live.current.finished) return null;
    update({ busy: true, error: "" });
    try { const value = await operation(); if (!live.current.finished) assertOwner(); return value ?? null; }
    catch (error) { assertOwner(); update({ error: String(error) }); }
    finally { update({ busy: false }); }
    return null;
  }
  function card(): Card { if (live.current.card === null) throw new Error("角色卡尚未加载"); return live.current.card; }
  function group(): Group { if (live.current.group === null) throw new Error("群组尚未加载"); return live.current.group; }
  function changeCard(patch: Partial<Card>): void { assertOwner(); if (!live.current.busy) update({ card: { ...card(), ...patch } }); }
  function changeGroup(patch: Partial<Group>): void { assertOwner(); if (!live.current.busy) update({ group: { ...group(), ...patch } }); }
  /** Reads independent theme names on demand without blocking cancellation. */
  async function loadThemes(): Promise<void> {
    try {
      const themes = await request({ action: "listThemeChoices" });
      if (live.current.finished) return;
      assertOwner();
      const picker = live.current.picker;
      update({ themes, themeError: "", ...(picker !== null && (picker.key === "theme" || picker.key === "entity-theme-picker") ? { picker: { ...picker, choices: themes } } : {}) });
    } catch (error) {
      if (live.current.finished) return;
      try { assertOwner(); } catch { return; }
      update({ themeError: String(error) });
    }
  }
  /** Updates the avatar after entity content is usable; failures retain its placeholder. */
  async function loadDefaultAvatar(): Promise<void> {
    try {
      const avatar = await ToolPkg.readResource("character_default_avatar", "operit-avatar.png");
      if (avatar.trim() === "" || live.current.finished) return;
      assertOwner(); update({ avatar });
    } catch { /* Image lookup must not prevent entity editing or cancellation. */ }
  }
  /** Loads the frame gallery once per card editor and keeps local paths out of the draft. */
  async function loadEditorAssets(): Promise<void> {
    if (live.current.themes === null) void loadThemes();
    if (input.entity !== "card" || Object.keys(live.current.framePaths).length) return;
    const paths = await Promise.all(avatarFrames.map(async frame => [frame.uri, await frame.open()] as const));
    assertOwner(); update({ framePaths: Object.fromEntries(paths) });
  }
  /** Resolves exactly the requested saved entity; never substitutes the active/default role. */
  async function load(): Promise<void> {
    await act(async () => {
      const [snapshot] = await Promise.all([
        request({ action: "snapshot" }), live.current.editing && loadEditorAssets(),
      ]);
      assertOwner();
      const record = input.mode === "create"
        ? input.entity === "card" ? createCharacterDraft() : createGroupDraft()
        : input.entity === "card" ? snapshot.cards.find(value => value.id === input.id) : snapshot.groups.find(value => value.id === input.id);
      if (record === undefined) throw new Error("预览实体不存在：" + input.id);
      assertOwner(); update({ snapshot, tags: copy(snapshot.tags), card: input.entity === "card" ? copy(record as Card) : null, group: input.entity === "group" ? copy(record as Group) : null, loading: false });
      if (input.entity === "group" || avatarSource(record as Card) === null) void loadDefaultAvatar();
      if (live.current.editing) void loadThemes();
    });
    if (live.current.loading) update({ loading: false });
  }
  /** Native close/back cancels a nested draft first, and terminates only its actual root request. */
  async function close(): Promise<ToolPkgTypes.JsonValue> {
    assertOwner(); if (live.current.busy || live.current.finished) return null;
    if (live.current.expanded !== null) { update({ expanded: null, fullscreen: false }); return null; }
    if (live.current.picker !== null) { update({ picker: null }); return null; }
    if (live.current.toolDraft !== null) { update({ toolDraft: null }); return null; }
    if (live.current.exporting) { update({ exporting: false, exportContent: "" }); return null; }
    if (live.current.tagManaging && live.current.tagDraft === null) { update({ tagManaging: false }); return null; }
    if (live.current.tagDraft !== null) { update({ tagDraft: null, tagDeleting: false }); return null; }
    if (live.current.deleting) { update({ deleting: false }); return null; }
    if (input.mode === "preview" && live.current.editing) {
      const snapshot = live.current.snapshot;
      if (snapshot === null) throw new Error("预览数据尚未加载");
      update({ editing: false, tab: 0, error: "", tags: copy(snapshot.tags), tagChanges: { created: [], updated: [], deleted: [] }, card: input.entity === "card" ? copy(snapshot.cards.find(value => value.id === input.id) ?? card()) : null,
        group: input.entity === "group" ? copy(snapshot.groups.find(value => value.id === input.id) ?? group()) : null }); return null;
    }
    update({ finished: true });
    return input.mode === "preview" ? lifecycle.complete() : lifecycle.cancel();
  }
  /** Opens the same editor from a read-only presentation. */
  async function edit(): Promise<void> {
    await act(async () => {
      await loadEditorAssets();
      assertOwner(); update({ editing: true, tab: 0 });
    });
  }
  /** Expands readonly bindings without mutating records or blocking dismissal. */
  function togglePreviewConfiguration(): void {
    assertOwner();
    const expanded = !live.current.previewConfigurationExpanded;
    update({ previewConfigurationExpanded: expanded });
    if (expanded && (live.current.card ?? live.current.group)?.themeConfigId != null && live.current.themes === null) void loadThemes();
  }
  /** Writes the complete draft through the authoritative plugin service before completing. */
  async function save(): Promise<ToolPkgTypes.JsonValue> {
    return act(async () => {
      let snapshot: Snapshot;
      if (input.entity === "card") {
        const draft = card(); if (draft.name.trim() === "") throw new Error("角色名称不能为空");
        let bindingChanged = input.mode === "create";
        let memoryBindingChanged = input.mode === "create";
        if (input.mode !== "create") {
          const original = live.current.snapshot!.cards.find(value => value.id === input.id);
          if (original === undefined) throw new Error("角色卡已不存在");
          bindingChanged = !sameCharacterModelBinding(original, draft);
          memoryBindingChanged = original.memoryBindingMode !== draft.memoryBindingMode || original.sharedMemoryId !== draft.sharedMemoryId;
        }
        const bindingStatus = characterModelBindingStatus(draft, live.current.snapshot!.models);
        if (bindingChanged && bindingStatus.needsRebind) throw new Error(bindingStatus.label);
        if (memoryBindingChanged && draft.memoryBindingMode === "SHARED" && !live.current.snapshot?.stores.some(store => store.id === draft.sharedMemoryId)) throw new Error("请选择有效的共享记忆库");
        snapshot = await request({ action: "saveCharacter", card: copy(draft), create: input.mode === "create", tagChanges: copy(live.current.tagChanges) });
      } else {
        const draft = group(); if (draft.name.trim() === "") throw new Error("群组名称不能为空");
        snapshot = await request({ action: "saveGroup", group: copy(draft), create: input.mode === "create" });
      }
      const previousSnapshot = live.current.snapshot!;
      assertOwner(); update({ snapshot, editing: false, tab: 0, tags: copy(snapshot.tags), tagChanges: { created: [], updated: [], deleted: [] },
        card: input.entity === "card" ? copy(snapshot.cards.find(value => value.id === input.id) ?? card()) : null,
        group: input.entity === "group" ? copy(snapshot.groups.find(value => value.id === input.id) ?? group()) : null });
      if (input.mode !== "preview") {
        const before = previousSnapshot;
        const saved = input.mode === "create"
          ? (input.entity === "card" ? snapshot.cards.find(value => !before.cards.some(old => old.id === value.id)) : snapshot.groups.find(value => !before.groups.some(old => old.id === value.id)))
          : input.entity === "card" ? snapshot.cards.find(value => value.id === input.id) : snapshot.groups.find(value => value.id === input.id);
        if (saved === undefined) throw new Error("保存结果缺少实体标识");
        update({ finished: true }); return lifecycle.complete("saved", saved.id);
      }
      return null;
    });
  }
  /** Stages label changes with the card transaction; cancelling never writes shared tags. */
  async function stageTag(): Promise<ToolPkgTypes.JsonValue> {
    return act(async () => {
      const draft = live.current.tagDraft; if (draft === null) throw new Error("没有标签草稿");
      const changes = copy(live.current.tagChanges);
      let tags = copy(live.current.tags), attachedTagIds = [...card().attachedTagIds];
      if (live.current.tagDeleting) {
        tags = tags.filter(tag => tag.id !== draft.id); attachedTagIds = attachedTagIds.filter(id => id !== draft.id);
        if (changes.created.some(tag => tag.draftId === draft.id)) changes.created = changes.created.filter(tag => tag.draftId !== draft.id);
        else { changes.updated = changes.updated.filter(tag => tag.id !== draft.id); changes.deleted.push(draft.id); }
      } else {
        if (draft.name.trim() === "") throw new Error("标签名称不能为空");
        const id = draft.id === "" ? "draft_prompt_tag_" + (live.current.nextTag + 1) : draft.id;
        const tag = { ...draft, id, name: draft.name.trim(), description: draft.description.trim() };
        const { id: _id, ...values } = tag;
        if (draft.id === "") { tags.push(tag); attachedTagIds.push(id); changes.created.push({ draftId: id, values }); }
        else {
          tags = tags.map(value => value.id === id ? tag : value);
          const created = changes.created.find(value => value.draftId === id);
          if (created !== undefined) created.values = values;
          else { changes.updated = changes.updated.filter(value => value.id !== id); changes.updated.push(tag); }
        }
      }
      update({ tags, tagChanges: changes, card: { ...card(), attachedTagIds }, tagDraft: null, tagDeleting: false, nextTag: live.current.nextTag + 1 });
    });
  }
  async function remove(): Promise<ToolPkgTypes.JsonValue> {
    return act(async () => {
      await request(input.entity === "card" ? { action: "deleteCharacter", id: input.id } : { action: "deleteGroup", id: input.id }); assertOwner();
      update({ finished: true });
      return lifecycle.complete(input.mode === "preview" ? undefined : "deleted");
    });
  }
  /** Uses the existing host picker and file service; the selected asset remains plugin-owned. */
  /** Applies photo and frame edits only to the selected portrait. */
  function portraitPatch(user: boolean, patch: Partial<Card["userAvatar"]>): Partial<Card> {
    return user ? { userAvatar: { ...card().userAvatar, ...patch } } : patch;
  }
  /** Uses the existing host picker and file service; the selected asset remains plugin-owned. */
  async function chooseAvatar(layer: "avatar" | "avatar-frame" = "avatar", user = false): Promise<void> {
    await act(async () => {
      const selected = await ctx.openFilePicker({ picker: "image", allowMultiple: false, mimeTypes: ["image/*"], maxContentBytes: MAX_AVATAR_BYTES }); assertOwner();
      if (selected.cancelled) return;
      if (selected.files.length !== 1) throw new Error("请选择一个头像文件");
      const contentBase64 = readAvatarImport(selected.files[0], layer); assertOwner();
      const uri = await saveAvatar(contentBase64); assertOwner();
      if (input.entity === "card") {
        const patch = layer === "avatar-frame" ? { avatarFrameUri: uri, avatarFrameTransform: { ...defaultFrameTransform } } : { avatarUri: uri };
        update({ card: { ...card(), ...portraitPatch(user, patch) } });
      }
      else update({ group: { ...group(), avatarUri: uri } });
    });
  }
  // Geometry below follows main's OperitDialogScaffold / CharacterCardEditorDialog,
  // not a host-owned character widget: header 24/22/16/12, actions 24/0/24/20,
  // body 18/10/18/10, field bottom gap 12, radius 28, 760 x 820 bounds.
  const colors = ctx.MaterialTheme.colorScheme, enabled = !state.busy && !state.finished;
  const paragraph = (value: string): ComposeNode => ctx.UI.Text({ text: value, fillMaxWidth: true, style: "bodyMedium" });
  const caption = (value: string): ComposeNode => ctx.UI.Text({ text: value, fillMaxWidth: true, style: "bodySmall", color: colors.onSurfaceVariant });
  const section = (title: string, value: string): ComposeNode => ctx.UI.Column({ key: "preview-" + title, fillMaxWidth: true, paddingBottom: 12, spacing: 6 }, [
    ctx.UI.Text({ text: title, style: "labelLarge", color: colors.onSurfaceVariant }),
    ctx.UI.SelectionContainer({}, paragraph(value)),
  ]);
  /** A single native field with the same fullscreen suffix and line limits as main. */
  const field = (key: string, label: string, value: string, apply: (value: string) => void, maxLines = 1): ComposeNode =>
    ctx.UI.Box({ fillMaxWidth: true, paddingBottom: 12 }, ctx.UI.TextField({ key: "entity-field-" + key, label, value, fillMaxWidth: true, enabled,
      singleLine: maxLines === 1, minLines: maxLines, maxLines, style: {}, onValueChange: apply,
      ...(maxLines === 1 ? {} : { suffixIconWidth: 36, suffixIconHeight: 36, trailingIcon: ctx.UI.Box({ width: 36, height: 36, contentAlignment: "center" }, ctx.UI.IconButton({ key: "entity-expand-" + key, width: 28, height: 28, contentPadding: { horizontal: 0, vertical: 0 }, enabled,
        onClick: () => { assertOwner(); update({ expanded: { key, label, value, apply }, fullscreen: true }); } }, ctx.UI.Icon({ name: "Fullscreen", size: 18 }))) }),
    }));
  const check = (key: string, label: string, checked: boolean, apply: (checked: boolean) => void): ComposeNode =>
    ctx.UI.Row({ key, fillMaxWidth: true, verticalAlignment: "center", spacing: 8 }, [ctx.UI.Checkbox({ checked, enabled, onCheckedChange: apply }), ctx.UI.Text({ text: label, weight: 1 })]);
  const configure = (key: string, label: string, value: string, apply: () => void): ComposeNode => ctx.UI.Box({ fillMaxWidth: true, paddingBottom: 12 },
    ctx.UI.Surface({ key, fillMaxWidth: true, color: "transparent", onClick: enabled ? apply : undefined },
      ctx.UI.InputDecorator({ label, enabled }, ctx.UI.Row({ fillMaxWidth: true, verticalAlignment: "center", spacing: 12 }, [ctx.UI.Text({ text: value, weight: 1, maxLines: 1, overflow: "ellipsis", style: "bodyMedium" }), ctx.UI.Icon({ name: "Tune", size: 24 })]))));
  const select = (key: string, label: string, value: string | null, choices: readonly { id: string; label: string; subtitle?: string }[], apply: (value: string | null) => void, empty = text("unbound")): ComposeNode =>
    configure(key, label, choices.find(option => option.id === value)?.label ?? (value === null ? empty : (format("boundConfigurationNotFound", value))), () => {
      assertOwner(); update({ picker: { title: (format("select", label)), key, value, choices, apply, query: "" } });
    });
  const binding = (key: string, title: string, subtitleOff: string, subtitleOn: string, checked: boolean, apply: (checked: boolean) => void, children: ComposeNode[], switchEnabled = true): ComposeNode =>
    ctx.UI.Box({ key, fillMaxWidth: true, paddingBottom: 7 }, ctx.UI.Box({ fillMaxWidth: true, modifier: ctx.Modifier.border(1, colors.outlineVariant.copy({ alpha: 0.24 }), { cornerRadius: 12 }), paddingHorizontal: 10, paddingVertical: 6 },
      ctx.UI.Column({ fillMaxWidth: true }, [
        ctx.UI.Row({ fillMaxWidth: true, modifier: ctx.Modifier.heightIn({ minHeight: 46 }), verticalAlignment: "center", spacing: 8 }, [
          ctx.UI.Column({ weight: 1, spacing: 1 }, [ctx.UI.Text({ text: title, fontSize: 14, fontWeight: "700", color: enabled && switchEnabled ? colors.onSurface : colors.onSurface.copy({ alpha: 0.46 }) }), ctx.UI.Text({ text: checked ? subtitleOn : subtitleOff, fontSize: 12, color: enabled && switchEnabled ? colors.onSurfaceVariant : colors.onSurfaceVariant.copy({ alpha: 0.46 }) })]),
          ctx.UI.Switch({ key: key + "-switch", checked, enabled: enabled && switchEnabled, modifier: ctx.Modifier.scale(0.82), onCheckedChange: apply }),
        ]),
        ...(checked || !switchEnabled ? [ctx.UI.Spacer({ height: 6 }), ...children] : []),
      ])));
  // Keep form padding inside the scroll clip, as main's tab body does.
  // An outlined field's floating label paints above its own layout bounds.
  const body = (key: string, children: ComposeNode[], padding = { paddingStart: 18, paddingTop: 10, paddingEnd: 18, paddingBottom: 10 }): ComposeNode =>
    ctx.UI.LazyColumn({ key, fillMaxWidth: true }, children.map((child, index) =>
      ctx.UI.Box({ key: key + "-item-" + String(child.props?.key ?? index), fillMaxWidth: true,
        paddingStart: padding.paddingStart, paddingEnd: padding.paddingEnd,
        paddingTop: index === 0 ? padding.paddingTop : 0,
        paddingBottom: index === children.length - 1 ? padding.paddingBottom : 0,
      }, child)));
  const tabs = (key: string, labels: string[], selected: number, apply: (tab: number) => void): ComposeNode => ctx.UI.PrimaryTabRow({ key, fillMaxWidth: true, selectedTabIndex: selected,
    tabs: labels.map((label, tab) => ctx.UI.Tab({ key: key + "-" + tab, selected: selected === tab, enabled, onClick: () => { assertOwner(); apply(tab); } }, ctx.UI.Text({ text: label, style: "titleSmall" }))),
  });
  const standardButton = (key: string, label: string, action: () => Promise<ToolPkgTypes.JsonValue> | Promise<void> | ToolPkgTypes.JsonValue | void, filled = false): ComposeNode =>
    filled ? ctx.UI.Button({ key, text: label, enabled, onClick: action }) : ctx.UI.TextButton({ key, text: label, enabled, onClick: action });
  /** Same shared shell geometry as main, assembled exclusively from generic DSL controls. */
  function shell(title: string, child: ComposeNode, actions: ComposeNode[], width = 760, height = 820, plainBody = false, reading = false): ComposeNode {
    return ctx.UI.Column({ key: "native-entity-panel", ...(state.fullscreen ? { fillMaxSize: true } : { width, height }), modifier: ctx.Modifier.clip({ cornerRadius: state.fullscreen ? 0 : 28 }) }, [
      ctx.UI.Row({ key: "entity-header", fillMaxWidth: true, paddingStart: 24, paddingTop: reading ? 18 : 22, paddingEnd: 16, paddingBottom: reading ? 8 : 12, verticalAlignment: "center" }, [
        ctx.UI.Text({ text: title, style: reading ? "labelLarge" : "headlineSmall", fontWeight: reading ? "600" : "700", ...(reading ? { color: colors.onSurfaceVariant, fontSize: 14 } : {}), maxLines: 2, overflow: "ellipsis", weight: 1 }),
        ctx.UI.IconButton({ key: "entity-close", icon: "Close", enabled, onClick: close }),
      ]),
      ...(state.busy ? [ctx.UI.LinearProgressIndicator({ fillMaxWidth: true })] : []),
      ...(state.error === "" ? [] : [ctx.UI.Text({ key: "entity-error", text: state.error, color: colors.error, fillMaxWidth: true, paddingHorizontal: 24, paddingBottom: 12 })]),
      ctx.UI.Box({ key: "entity-content", weight: 1, fillMaxWidth: true, ...(plainBody ? {} : { paddingStart: 24, paddingTop: 16, paddingEnd: 24, paddingBottom: 20 }) }, child),
      ctx.UI.FlowRow({ key: "entity-footer", fillMaxWidth: true, paddingStart: 24, paddingTop: 0, paddingEnd: 24, paddingBottom: 20, horizontalArrangement: "end", spacing: 8, runSpacing: 8 }, actions),
    ]);
  }
  const rowCardStyle = (selected: boolean) => ({
    backgroundShape: { cornerRadius: 10 },
    background: selected ? colors.primaryContainer.copy({ alpha: 0.16 }) : colors.surfaceContainerHighest.copy({ alpha: 0.28 }),
    modifier: ctx.Modifier.border(1, selected ? colors.primary.copy({ alpha: 0.45 }) : colors.outlineVariant.copy({ alpha: 0.28 }), { cornerRadius: 10 }),
  });
  const sectionPanel = (key: string, title: string, actions: ComposeNode[], children: ComposeNode[]) =>
    ctx.UI.Column({ key, fillMaxWidth: true, paddingBottom: 12, spacing: 6 }, [
      ctx.UI.Row({ fillMaxWidth: true, verticalAlignment: "center" }, [
        ctx.UI.Text({ text: title, weight: 1, style: "titleSmall", fontWeight: "700" }),
        ...actions,
      ]),
      ...children,
    ]);
  /** Keeps each layer independently selectable and removable beside the live preview. */
  function imageControl(layer: "avatar" | "avatar-frame", label: string, clear?: () => void): ComposeNode {
    const frame = layer === "avatar-frame";
    const tooltip = frame ? "clearAvatarFrame" : input.entity === "group" ? "useTheMemberCollage" : "clear";
    return ctx.UI.Row({ fillMaxWidth: true, verticalAlignment: "center", spacing: 4 }, [
      ctx.UI.Text({ text: label, weight: 1, fontSize: 12, maxLines: 2, overflow: "ellipsis" }),
      standardButton("entity-choose-" + layer, text(frame ? "avatarFrameUpload" : "choose"), () => chooseAvatar(layer)),
      ...(clear ? [ctx.UI.IconButton({ key: "entity-clear-" + layer, enabled, width: 30, height: 30,
        tooltip: text(tooltip), onClick: clear, contentPadding: { horizontal: 6, vertical: 6 } },
        ctx.UI.Icon({ name: "Close", size: 16, tint: colors.onSurfaceVariant }))] : []),
    ]);
  }
  /** Stages one built-in frame without writing a file or changing the portrait. */
  function frameGallery(current: string | null, user = false): ComposeNode {
    const prefix = user ? "entity-user-frame-" : "entity-frame-";
    return ctx.UI.Row({ key: prefix + "gallery", fillMaxWidth: true, spacing: 4 }, avatarFrames.map(({ id, label, uri }) => {
      const selected = current === uri;
      return ctx.UI.Column({ key: prefix + id, weight: 1, horizontalAlignment: "center", paddingVertical: 4, spacing: 2,
        ...(selected ? rowCardStyle(true) : {}),
        ...(enabled ? { onClick: () => changeCard(portraitPatch(user, { avatarFrameUri: uri, avatarFrameTransform: { ...defaultFrameTransform } })) } : {}),
      }, [
        ctx.UI.Image({ path: state.framePaths[uri], width: 38, height: 38, contentScale: "fit" }),
        ctx.UI.Text({ text: text(label), fontSize: 10.5, maxLines: 1, overflow: "ellipsis",
          fontWeight: selected ? "600" : "500", color: selected ? colors.primary : colors.onSurfaceVariant }),
      ]);
    }));
  }
  /** Adjusts only the custom artwork, in percentages of the fixed canvas. */
  function frameControls(draft: Card["userAvatar"], user = false): ComposeNode[] {
    const { avatarFrameUri, avatarFrameTransform } = draft;
    if (!avatarFrameUri || avatarFrames.some(frame => frame.uri === avatarFrameUri)) return [];
    /** Reads the live transform so consecutive slider events preserve the other axes. */
    function slider(field: keyof Card["avatarFrameTransform"], label: string, min: number, max: number): ComposeNode {
      return memorySlider(ctx, (user ? "entity-user-frame-" : "entity-frame-") + field, label, "Tune", String(avatarFrameTransform[field]),
        value => {
          const current = user ? card().userAvatar : card();
          changeCard(portraitPatch(user, { avatarFrameTransform: { ...current.avatarFrameTransform, [field]: Number(value) } }));
        },
        { min, max, enabled });
    }
    return [slider("scale", text("frameScale"), 50, 200), slider("offsetX", text("frameOffsetX"), -50, 50),
      slider("offsetY", text("frameOffsetY"), -50, 50)];
  }
  /** Shares one compact image panel between cards and groups. */
  function avatarRow(image: ComposeNode, custom: boolean, clear: () => void): ComposeNode {
    const layers = state.card;
    const label = custom ? "customAvatar" : state.card ? "characterAvatar" : "autoComposedFromMembersInOrderUpTo9";
    const controls = [imageControl("avatar", text(label), custom ? clear : undefined)];
    if (layers) controls.push(ctx.UI.Spacer({ height: 4 }), imageControl("avatar-frame", text("avatarFrame"),
      layers.avatarFrameUri ? () => changeCard({ avatarFrameUri: null, avatarFrameTransform: { ...defaultFrameTransform } }) : undefined));
    return ctx.UI.Box({ fillMaxWidth: true, paddingBottom: 12 }, ctx.UI.InputDecorator({ label: text(layers ? "characterAvatar" : label), enabled },
      ctx.UI.Column({ fillMaxWidth: true, spacing: 5, ...rowCardStyle(false), paddingHorizontal: 10, paddingVertical: 7 }, [
        ctx.UI.Row({ key: "entity-avatar-row", fillMaxWidth: true, spacing: 10, verticalAlignment: "center" }, [
          image, ctx.UI.Column({ weight: 1, spacing: 3 }, controls),
        ]),
        ...(layers ? [...frameControls(layers), ctx.UI.Spacer({ height: 4 }), frameGallery(layers.avatarFrameUri)] : []),
      ])));
  }

  /** Renders saved member images and the original portrait of the current draft. */
  function portrait({ name, avatarUri }: Pick<Card, "name" | "avatarUri">, size: number, key?: string): ComposeNode {
    return ctx.UI.Image({ key, width: size, height: size, contentDescription: name, contentScale: "crop",
      ...(avatarUri === null ? { path: state.avatar ?? undefined } : { uri: avatarUri }),
      modifier: ctx.Modifier.clip({ type: "circle" }) });
  }

  /** Renders the selected source and frame without committing either layer. */
  function portraitPreview(draft: Card, user: boolean, source: string | null): ComposeNode {
    const layers = user ? draft.userAvatar : draft;
    const image = { name: user ? draft.userName : draft.name, avatarUri: source };
    const key = user ? "entity-user-preview" : "entity-edit-avatar", size = user ? 84 : 60;
    if (user && !source) {
      return ctx.UI.Box({ key, width: size, height: size, contentAlignment: "center",
        background: colors.primary.copy({ alpha: 0.09 }), backgroundShape: { cornerRadius: size / 2 } },
        ctx.UI.Icon({ name: "PersonOutline", size: 42, tint: colors.primary }));
    }
    const preset = avatarFrames.find(frame => frame.uri === layers.avatarFrameUri);
    const frame = preset ? state.framePaths[preset.uri] : layers.avatarFrameUri;
    const { scale, offsetX, offsetY } = layers.avatarFrameTransform;
    return frame
      ? ctx.UI.Box({ key, width: size, height: size, contentAlignment: "center", modifier: ctx.Modifier.clipToBounds() }, [
          portrait(image, size * 4 / 5),
          ctx.UI.Image({ key: key + "-frame", uri: frame, width: size, height: size, contentScale: "fit",
            modifier: ctx.Modifier.offset(size * offsetX / 100, size * offsetY / 100).scale(scale / 100) }),
        ])
      : portrait(image, size, key);
  }

  /** Edits only the character portrait on the first page. */
  function avatarEditor(draft: Card): ComposeNode {
    const saved = state.snapshot!.cards.find(item => item.id === draft.id);
    const source = avatarSource(saved, draft.avatarUri);
    return avatarRow(portraitPreview(draft, false, source), source !== null, () => {
      changeCard({ avatarUri: null });
      if (live.current.avatar === null) void loadDefaultAvatar();
    });
  }

  /** Keeps personal display overrides separate from the character's identity and prompts. */
  function userAppearance(draft: Card): ComposeNode[] {
    const layers = draft.userAvatar;
    const saved = state.snapshot!.cards.find(item => item.id === draft.id);
    const source = avatarSource(saved?.userAvatar, layers.avatarUri);
    const custom = source !== null;
    const scope = draft.name.trim() ? format("chatLookScope", draft.name.trim()) : text("newCardLookScope");
    return [
      ctx.UI.Column({ key: "entity-user-profile", fillMaxWidth: true, spacing: 9, paddingBottom: 14 }, [
        ctx.UI.Text({ text: scope, fontSize: 12.5, color: colors.onSurfaceVariant, fillMaxWidth: true }),
        ctx.UI.Column({ fillMaxWidth: true, horizontalAlignment: "center", paddingTop: 8, paddingBottom: 4 }, [
          portraitPreview(draft, true, source),
          ctx.UI.FlowRow({ fillMaxWidth: true, horizontalArrangement: "center", spacing: 6 }, [
            standardButton("entity-user-choose-avatar", text(custom ? "changeMyAvatar" : "chooseMyAvatar"), () => chooseAvatar("avatar", true)),
            ...(custom ? [standardButton("entity-user-clear-avatar", text("defaultMyAvatar"), () =>
              changeCard({ userAvatar: { avatarUri: null, avatarSourceUri: null, avatarFrameUri: null, avatarFrameTransform: { ...defaultFrameTransform } } }))] : []),
          ]),
        ]),
        field("userName", text("myChatName"), draft.userName, userName => changeCard({ userName })),
        caption(text("myChatNameHint")),
      ]),
      sectionPanel("entity-user-frames", text("avatarFrame"),
        custom ? [
          ...(layers.avatarFrameUri ? [standardButton("entity-user-clear-avatar-frame", text("removeMyFrame"), () =>
            changeCard(portraitPatch(true, { avatarFrameUri: null, avatarFrameTransform: { ...defaultFrameTransform } })))] : []),
          standardButton("entity-user-choose-avatar-frame", text("uploadMyFrame"), () => chooseAvatar("avatar-frame", true)),
        ] : [],
        custom ? [frameGallery(layers.avatarFrameUri, true), ...frameControls(layers, true)] : [caption(text("choosePhotoFirst"))]),
    ];
  }
  let panel: ComposeNode;
  const cancel = standardButton("entity-cancel", text("cancel"), close);
  if (state.expanded !== null) {
    const expanded = state.expanded;
    panel = shell(expanded.label, ctx.UI.TextField({ key: "entity-expanded-input", label: expanded.label, value: expanded.value, fillMaxSize: true, minLines: 16, maxLines: 40, enabled, onValueChange: value => { assertOwner(); if (live.current.expanded !== null) update({ expanded: { ...live.current.expanded, value } }); } }), [cancel,
      standardButton("entity-primary", text("save"), () => { assertOwner(); const draft = live.current.expanded; if (draft !== null) { draft.apply(draft.value); update({ expanded: null, fullscreen: false }); } }, true),
    ], 760, 620);
  } else if (state.picker !== null) {
    const picker = state.picker;
    const themePending = (picker.key === "theme" || picker.key === "entity-theme-picker") && state.themes === null;
    const choose = (id: string | null): void => { assertOwner(); picker.apply(id); update({ picker: null }); };
    const choices = picker.choices.filter(option => (option.label + " " + (option.subtitle ?? "")).toLowerCase().includes(picker.query.trim().toLowerCase()));
    panel = shell(picker.title, ctx.UI.Column({ fillMaxSize: true }, [
      field("picker-query", text("search"), picker.query, query => { assertOwner(); if (live.current.picker !== null) update({ picker: { ...live.current.picker, query } }); }),
      ...(themePending ? [state.themeError === "" ? caption(text("loadingThemeConfigurations")) : ctx.UI.Column({ fillMaxWidth: true }, [ctx.UI.Text({ text: state.themeError, color: colors.error }), standardButton("entity-picker-retry", text("reloadThemes"), loadThemes)])] : []),
      ctx.UI.LazyColumn({ key: "entity-picker-list", weight: 1, fillMaxWidth: true }, [
        ctx.UI.Row({ key: "entity-picker-clear", fillMaxWidth: true, paddingHorizontal: 8, paddingVertical: 9, verticalAlignment: "center", spacing: 10, onClick: () => choose(null) }, [ctx.UI.Icon({ name: picker.value === null ? "CheckCircle" : "CircleOutlined", size: 20, tint: picker.value === null ? colors.primary : colors.onSurfaceVariant }), paragraph(text("followGlobalUnbound"))]),
        ...choices.map(option => ctx.UI.Row({ key: "entity-picker-" + option.id, fillMaxWidth: true, paddingHorizontal: 8, paddingVertical: 9, verticalAlignment: "center", spacing: 10, onClick: () => choose(option.id) }, [ctx.UI.Icon({ name: picker.value === option.id ? "CheckCircle" : "CircleOutlined", size: 20, tint: picker.value === option.id ? colors.primary : colors.onSurfaceVariant }), ctx.UI.Column({ weight: 1 }, [paragraph(option.label), ...(option.subtitle === undefined ? [] : [caption(option.subtitle)])])])),
      ]),
    ]), [cancel], 580, 560);
  } else if (state.toolDraft !== null && state.snapshot !== null) {
    const draft = state.toolDraft, catalog = state.snapshot.toolCatalog;
    const names = [text("builtInTools"), text("plugins"), text("skills"), text("mcp")], keys = ["allowedBuiltinTools", "allowedPackages", "allowedSkills", "allowedMcpServers"] as const;
    const key = keys[state.toolTab], available = [catalog.builtinTools, catalog.packages, catalog.skills, catalog.mcpServers][state.toolTab];
    // Keep stored sources removable after a tool is renamed, uninstalled or disconnected.
    const options = [...available, ...[...new Set(draft[key])].filter(name => !available.some(option => option.name === name))
      .map(name => ({ name, displayName: format("sourceUnavailable", name), description: "" }))];
    const visible = options.filter(option => (option.name + " " + option.displayName + " " + option.description).toLowerCase().includes(state.toolQuery.toLowerCase()));
    const allSelected = visible.length > 0 && visible.every(option => draft[key].includes(option.name));
    /** Toggles the current search results without changing selections in other tabs. */
    const toggleAll = (): void => {
      assertOwner(); const policy = live.current.toolDraft; if (policy === null) return;
      const selected = new Set(policy[key]);
      for (const option of visible) { if (allSelected) selected.delete(option.name); else selected.add(option.name); }
      update({ toolDraft: { ...policy, [key]: [...selected] } });
    };
    const children = visible.map(option => check("entity-tool-" + key + "-" + option.name, option.displayName, draft[key].includes(option.name), checked => {
      assertOwner(); const policy = live.current.toolDraft; if (policy !== null) update({ toolDraft: { ...policy, [key]: checked ? [...policy[key], option.name] : policy[key].filter(name => name !== option.name) } });
    }));
    panel = shell(text("configureAllowedTools"), ctx.UI.Column({ fillMaxSize: true }, [tabs("entity-tool-tabs", names, state.toolTab, toolTab => update({ toolTab })),
      ctx.UI.Row({ fillMaxWidth: true, paddingHorizontal: 18, paddingTop: 10, spacing: 8, verticalAlignment: "center" }, [
        ctx.UI.Box({ weight: 1 }, field("tool-query", text("search"), state.toolQuery, toolQuery => update({ toolQuery }))),
        ctx.UI.TextButton({ key: "entity-tool-select-all", text: allSelected ? (text("deselectAll")) : (text("selectAll")), enabled: enabled && visible.length > 0, onClick: toggleAll }),
      ]),
      ctx.UI.Box({ weight: 1, fillMaxWidth: true }, body("entity-tool-list", children)),
    ]), [cancel, standardButton("entity-primary", text("ok"), () => { assertOwner(); if (live.current.toolDraft !== null) changeCard({ toolAccessConfig: copy(live.current.toolDraft) }); update({ toolDraft: null }); }, true)], 760, 620, true);
  } else if (state.exporting) {
    /** Serializes saved entity data and suggests a portable export file name. */
    const exportFile = async (format: "operit" | "tavern"): Promise<void> => { await act(async () => {
      const content = input.entity === "card" ? await request({ action: "exportCharacter", id: input.id, format }) : await request({ action: "exportGroup", id: input.id });
      assertOwner();
      const name = input.entity === "card" ? card().name : group().name;
      update({ exportContent: content, exportName: name.replace(/[<>:"/\\|?*\u0000-\u001f]/g, "_") + "-" + format + ".json" });
    }); };
    /** Opens the host save selector and retains the export preview on cancellation or error. */
    const writeExport = async (): Promise<void> => { await act(async () => {
      const result = await ctx.saveFile({ suggestedName: live.current.exportName, content: live.current.exportContent, mimeType: "application/json", extensions: ["json"] });
      assertOwner();
      if (result.cancelled) return;
      update({ exporting: false, exportContent: "", exportName: "" });
    }); };
    panel = shell(text("export"), state.exportContent === "" ? ctx.UI.Column({ fillMaxWidth: true, spacing: 8 }, [standardButton("entity-export-json", text("exportJson"), () => exportFile("operit")), ...(input.entity === "card" ? [standardButton("entity-export-tavern", text("exportTavernJson"), () => exportFile("tavern"))] : [])]) : body("entity-export-body", [caption(text("clickSaveFileToChooseWhereToStoreIt")), section("JSON", state.exportContent)]), [cancel, ...(state.exportContent === "" ? [] : [standardButton("entity-export-save", text("saveFile"), writeExport, true)])], state.exportContent === "" ? 420 : 760, state.exportContent === "" ? 240 : 620);
  } else if (state.tagDraft !== null) {
    const draft = state.tagDraft;
    const children = state.tagDeleting ? [paragraph(format("deleteTag", draft.name))] : ([ ["name", text("tagName"), 1], ["description", text("description"), 1], ["promptContent", text("promptContent"), 6] ] as const).map(([key, label, lines]) => field("tag-" + key, label, draft[key], value => { assertOwner(); if (live.current.tagDraft !== null) update({ tagDraft: { ...live.current.tagDraft, [key]: value } }); }, lines));
    panel = shell(state.tagDeleting ? (text("deleteTag2")) : draft.id === "" ? (text("createTag")) : (text("editTag")), body("entity-tag-body", children, { paddingStart: 0, paddingTop: 0, paddingEnd: 0, paddingBottom: 0 }), [
      ...(draft.id === "" || state.tagDeleting ? [] : [standardButton("entity-tag-delete", text("delete"), () => { assertOwner(); update({ tagDeleting: true }); })]), cancel, standardButton("entity-primary", state.tagDeleting ? (text("delete")) : (text("save")), stageTag, true),
    ], 620, state.tagDeleting ? 240 : 520);
  } else if (state.tagManaging) {
    panel = shell(text("manageTags"), body("entity-tag-manager", state.tags.map(tag => ctx.UI.Row({ key: "entity-tag-row-" + tag.id, fillMaxWidth: true, verticalAlignment: "center" }, [
      ctx.UI.Box({ weight: 1 }, check("entity-tag-" + tag.id, tag.name, state.card?.attachedTagIds.includes(tag.id) ?? false, checked => changeCard({ attachedTagIds: checked ? [...card().attachedTagIds, tag.id] : card().attachedTagIds.filter(id => id !== tag.id) }))),
      standardButton("entity-tag-edit-" + tag.id, text("edit"), () => { assertOwner(); update({ tagDraft: copy(tag) }); }),
      standardButton("entity-tag-remove-" + tag.id, text("delete"), () => { assertOwner(); update({ tagDraft: copy(tag), tagDeleting: true }); }),
    ])), { paddingStart: 0, paddingTop: 0, paddingEnd: 0, paddingBottom: 0 }), [standardButton("entity-tag-create", text("createTag"), () => { assertOwner(); update({ tagDraft: { id: "", name: "", description: "", promptContent: "", tagType: "CUSTOM" } }); }), standardButton("entity-cancel", text("done"), close)], 620, 560);
  } else if (state.deleting) {
    const name = state.card?.name ?? state.group?.name;
    panel = shell(text("confirmDeletion"), paragraph(format("deleteChatsBoundToItWillBeUnboundThisCannotBeUndone", name ?? "")), [standardButton("entity-cancel", text("cancel"), close), standardButton("entity-primary", text("delete"), remove, true)], 560, 240);
  } else {
    const pages: ComposeNode[][] = [[], [], [], []];
    if (state.loading) pages[0].push(ctx.UI.Box({ fillMaxSize: true, contentAlignment: "center" }, ctx.UI.LoadingIndicator({ size: 32 })));
    else if (state.snapshot === null) pages[0].push(standardButton("entity-retry", text("reload"), load));
    else if (state.card !== null) {
      const draft = state.card, snapshot = state.snapshot;
      if (!state.editing) {
        pages[0].push(...renderEntityPreview(ctx, { card: draft, group: null, snapshot, tags: state.tags, avatar: state.avatar, themes: state.themes,
          themeError: state.themeError, configurationExpanded: state.previewConfigurationExpanded, onToggleConfiguration: togglePreviewConfiguration }));
      } else {
        pages[0].push(field("name", text("characterName"), draft.name, name => changeCard({ name })), field("description", text("description"), draft.description, description => changeCard({ description })),
          avatarEditor(draft),
          field("characterSetting", text("characterSetting"), draft.characterSetting, characterSetting => changeCard({ characterSetting }), 6), field("openingStatement", text("openingStatement"), draft.openingStatement, openingStatement => changeCard({ openingStatement }), 3),
          ctx.UI.Column({ fillMaxWidth: true, paddingBottom: 12 }, [ctx.UI.Row({ fillMaxWidth: true, verticalAlignment: "center" }, [ctx.UI.Text({ text: text("tags"), weight: 1, fontWeight: "700" }), ctx.UI.TextButton({ key: "entity-tags-manage", enabled, onClick: () => { assertOwner(); update({ tagManaging: true }); } }, ctx.UI.Row({ spacing: 8, verticalAlignment: "center" }, [ctx.UI.Icon({ name: "Tune", size: 18 }), ctx.UI.Text({ text: text("manageTags") })]))]), ctx.UI.Spacer({ height: 6 }),
            state.tags.length === 0 ? caption(text("noPromptTagsYet")) : ctx.UI.FlowRow({ spacing: 8, runSpacing: 8 }, state.tags.map(tag => ctx.UI.FilterChip({ key: "entity-tag-" + tag.id, selected: draft.attachedTagIds.includes(tag.id), enabled, label: ctx.UI.Text({ text: tag.name, maxLines: 1, overflow: "ellipsis", modifier: ctx.Modifier.widthIn({ maxWidth: 160 }) }), onClick: () => { assertOwner(); changeCard({ attachedTagIds: card().attachedTagIds.includes(tag.id) ? card().attachedTagIds.filter(id => id !== tag.id) : [...card().attachedTagIds, tag.id] }); } }))),
          ]),
        );
        for (const [key, label, lines] of [["otherContentChat", text("additionalChatContent"), 4], ["otherContentVoice", text("additionalVoiceContent"), 4], ["advancedCustomPrompt", text("customAdvancedPrompt"), 4], ["marks", text("notes"), 3]] as const) pages[1].push(field(key, label, draft[key], value => changeCard({ [key]: value }), lines));
        const modelStatus = characterModelBindingStatus(draft, snapshot.models);
        const tts = snapshot.ttsConfigs.find(config => config.id === draft.ttsConfigId);
        const policy = draft.toolAccessConfig, count = policy.allowedBuiltinTools.length + policy.allowedPackages.length + policy.allowedSkills.length + policy.allowedMcpServers.length;
        pages[2].push(
          ...(modelStatus.needsRebind ? [
            ctx.UI.Text({ key: "entity-model-binding-error", text: modelStatus.label, color: colors.error, style: "bodyMedium" }),
            standardButton("entity-model-follow-global", text("followGlobalModel"), () => changeCard({ chatModelBindingMode: "FOLLOW_GLOBAL", chatProviderId: null, chatModelId: null })),
          ] : []),
          binding("entity-model", text("chatModel"), modelStatus.label, text("useAFixedModelConfiguration"), characterModelBindingMode(draft.chatModelBindingMode) === "FIXED_MODEL", checked => changeCard({ chatModelBindingMode: checked ? "FIXED_MODEL" : "FOLLOW_GLOBAL", chatModelId: checked ? card().chatModelId : null, chatProviderId: checked ? card().chatProviderId : null }), [select("entity-model-picker", text("chatModelConfiguration"), draft.chatProviderId === null || draft.chatModelId === null ? null : JSON.stringify([draft.chatProviderId, draft.chatModelId]), snapshot.models.map(value => ({ id: JSON.stringify([value.providerId, value.modelId]), label: value.modelId, subtitle: value.providerName })), selected => { const model = snapshot.models.find(value => JSON.stringify([value.providerId, value.modelId]) === selected); if (model === undefined) throw new Error("请选择有效的提供商与模型"); changeCard({ chatModelBindingMode: "FIXED_MODEL", chatProviderId: model.providerId, chatModelId: model.modelId }); }, text("selectAChatModel"))]),
          binding("entity-theme", text("themeConfiguration"), text("keepTheCurrentStandaloneTheme"), text("useTheCardSThemeConfiguration"), draft.themeConfigId !== null, checked => { if (!checked) changeCard({ themeConfigId: null }); else update({ picker: { title: text("selectThemeConfiguration"), key: "theme", value: draft.themeConfigId, choices: state.themes ?? [], apply: themeConfigId => changeCard({ themeConfigId }), query: "" } }); }, [select("entity-theme-picker", text("themeConfiguration"), draft.themeConfigId, state.themes ?? [], themeConfigId => changeCard({ themeConfigId }))]),
          binding("entity-tts", text("ttsConfiguration"), text("followGlobalTtsConfiguration"), text("useTheCardSTtsConfiguration"), draft.ttsConfigId !== null, checked => { if (!checked) changeCard({ ttsConfigId: null }); else update({ picker: { title: text("selectTtsConfiguration"), key: "tts", value: draft.ttsConfigId, choices: snapshot.ttsConfigs.map(config => ({ id: config.id, label: config.name, subtitle: config.providerType + " · " + config.voice })), apply: ttsConfigId => changeCard({ ttsConfigId }), query: "" } }); }, [select("entity-tts-picker", text("ttsConfiguration"), draft.ttsConfigId, snapshot.ttsConfigs.map(config => ({ id: config.id, label: config.name, subtitle: config.providerType + " · " + config.voice })), ttsConfigId => changeCard({ ttsConfigId }), tts?.name ?? (text("selectATtsConfiguration")))]),
          binding("entity-memory", text("memoryBinding"), text("useCharacterMemory"), text("useSharedMemory"), draft.memoryBindingMode === "SHARED", checked => changeCard({ memoryBindingMode: checked ? "SHARED" : "CHARACTER", sharedMemoryId: checked ? card().sharedMemoryId : null }), [snapshot.stores.length === 0 ? caption(text("noSharedMemoryStoreYet")) : select("entity-store-picker", text("sharedMemoryStore"), draft.sharedMemoryId, snapshot.stores.map(store => ({ id: store.id, label: store.name })), sharedMemoryId => changeCard({ sharedMemoryId }), text("selectASharedMemoryStore"))], snapshot.stores.length !== 0 || draft.memoryBindingMode === "SHARED"),
          binding("entity-memory-recall", text("memoryAutoRecall"), text("memoryAutoRecallOff"), text("memoryAutoRecallOn"), draft.memoryRecallEnabled, checked => changeCard({ memoryRecallEnabled: checked }), [caption(text("memoryAutoRecallHint"))]),
          binding("entity-tool", text("toolAccess"), text("followGlobalToolConfiguration"), text("chooseWhichToolsAreAllowed"), policy.enabled, checked => changeCard({ toolAccessConfig: { ...card().toolAccessConfig, enabled: checked } }), [configure("entity-tool-configure", text("configureAllowedTools"), format("configuredToolSources", count), () => { assertOwner(); update({ toolDraft: copy(card().toolAccessConfig), toolTab: 0, toolQuery: "" }); })]),
        );
        // References introduced by the plugin stay visible, without replacing main's sections.
        if (draft.sharedMemoryMounts.length !== 0) pages[2].push(section(text("sharedMemoryMounts"), JSON.stringify(draft.sharedMemoryMounts, null, 2)));
        if (state.themeError !== "") pages[2].push(ctx.UI.Text({ text: state.themeError, color: colors.error }), standardButton("entity-theme-retry", text("reloadThemes"), async () => { await act(loadThemes); }));
        pages[3].push(...userAppearance(draft));
      }
    } else if (state.group !== null && state.snapshot !== null) {
      const draft = state.group, snapshot = state.snapshot;
      if (!state.editing) pages[0].push(...renderEntityPreview(ctx, { card: null, group: draft, snapshot, tags: state.tags, avatar: state.avatar, themes: state.themes,
        themeError: state.themeError, configurationExpanded: state.previewConfigurationExpanded, onToggleConfiguration: togglePreviewConfiguration }));
      else {
        pages[0].push(field("name", text("groupName"), draft.name, name => changeGroup({ name })), field("description", text("description"), draft.description, description => changeGroup({ description })),
          ctx.UI.Box({ fillMaxWidth: true, paddingBottom: 12 }, ctx.UI.InputDecorator({ label: text("groupAvatar"), enabled }, ctx.UI.Row({ fillMaxWidth: true, verticalAlignment: "center", spacing: 12 }, [
            renderGroupAvatar(ctx, groupPortrait(draft, snapshot.cards), state.avatar, 44, "entity-edit-avatar"),
            ctx.UI.Text({ text: draft.avatarUri == null ? (text("autoComposedFromMembersInOrderUpTo9")) : (text("customAvatar")), style: "bodyMedium", weight: 1 }),
            standardButton("entity-choose-avatar", text("choose"), () => chooseAvatar("avatar")),
            ...(draft.avatarUri == null ? [] : [standardButton("entity-clear-avatar", text("useTheMemberCollage"), () => changeGroup({ avatarUri: null }))]),
          ]))),
          select("entity-theme-picker", text("themeConfiguration"), draft.themeConfigId, state.themes ?? [], themeConfigId => changeGroup({ themeConfigId })), ctx.UI.Text({ text: text("charactersInGroup"), style: "titleSmall", fontWeight: "700", paddingTop: 8, paddingBottom: 8 }));
        for (const option of snapshot.cards) {
          const selected = draft.members.some(member => member.characterCardId === option.id);
          pages[0].push(ctx.UI.Box({ fillMaxWidth: true, paddingBottom: 6 }, ctx.UI.Surface({ key: "entity-member-" + option.id, fillMaxWidth: true, color: selected ? colors.primaryContainer.copy({ alpha: 0.16 }) : colors.surfaceContainerHighest.copy({ alpha: 0.28 }), shape: { cornerRadius: 10 }, modifier: ctx.Modifier.border(1, selected ? colors.primary.copy({ alpha: 0.45 }) : colors.outlineVariant.copy({ alpha: 0.28 }), { cornerRadius: 10 }),
            onClick: () => { assertOwner(); const members = selected ? group().members.filter(member => member.characterCardId !== option.id) : [...group().members, { characterCardId: option.id, orderIndex: group().members.length }]; changeGroup({ members: members.map((member, orderIndex) => ({ ...member, orderIndex })) }); },
          }, ctx.UI.Row({ fillMaxWidth: true, paddingHorizontal: 12, paddingVertical: 8, spacing: 10, verticalAlignment: "center" }, [ctx.UI.Icon({ name: selected ? "CheckCircle" : "CircleOutlined", size: 18, tint: selected ? colors.primary : colors.onSurfaceVariant }), ctx.UI.Image({ width: 28, height: 28, ...(option.avatarUri === null ? { path: state.avatar ?? undefined } : { uri: option.avatarUri }), modifier: ctx.Modifier.clip({ type: "circle" }), contentScale: "crop", contentDescription: option.name }), ctx.UI.Column({ weight: 1 }, [ctx.UI.Text({ text: option.name, style: "bodyMedium", fontWeight: "700", maxLines: 1, overflow: "ellipsis" }), ...(option.description.trim() === "" ? [] : [caption(option.description)])])]))));
        }
      }
    }
    const isCard = state.card !== null;
    const reading = !state.editing;
    const page = reading ? body("entity-preview-body", pages[0], { paddingStart: 24, paddingTop: 8, paddingEnd: 24, paddingBottom: 24 }) : isCard ? ctx.UI.Column({ fillMaxSize: true }, [tabs("entity-tab", [text("basics"), text("content"), text("bindings"), text("myProfile")], state.tab, tab => update({ tab })), ctx.UI.HorizontalPager({ key: "entity-pager", weight: 1, fillMaxWidth: true, currentPage: state.tab, onPageChanged: tab => { assertOwner(); if (tab >= 0 && tab < pages.length) update({ tab }); } }, pages.map((children, index) => body("entity-body-" + index, children)))]) : body("entity-body", pages[0], { paddingStart: 0, paddingTop: 0, paddingEnd: 0, paddingBottom: 0 });
    const title = state.editing ? input.mode === "create" ? input.entity === "card" ? (text("createCharacterCard")) : (text("createGroup")) : input.entity === "card" ? (text("editCharacterCard")) : (text("editGroup")) : input.entity === "card" ? (text("characterCard")) : (text("characterGroup"));
    panel = shell(title, page, [
      ...(state.editing && input.mode !== "create" && !(isCard && state.tab === 3) ? [
        standardButton("entity-delete", text("delete"), () => { assertOwner(); update({ deleting: true }); }),
        standardButton("entity-export", text("export"), () => { assertOwner(); update({ exporting: true }); }),
      ] : []),
      standardButton("entity-cancel", state.editing ? (text("cancel")) : (text("close")), close),
      ...(state.snapshot === null || state.finished ? [] : [standardButton("entity-primary", state.editing ? (text("save")) : (text("edit")), state.editing ? save : edit, true)]),
    ], reading ? isCard ? 680 : 620 : isCard ? 760 : 620, reading ? 760 : 820, reading || isCard, reading);
  }
  return ctx.UI.Dialog({ key: "character-presentation", onLoad: load, closeOnDismissRequest: false, onDismissRequest: close,
    containerColor: colors.surfaceContainerHigh, shape: { cornerRadius: state.fullscreen ? 0 : 28 },
    properties: { fullscreen: state.fullscreen, usePlatformDefaultWidth: false, dismissOnClickOutside: false },
  }, panel);
}
