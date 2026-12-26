import { pickJson, saveJson } from "@api/Files";
import { updateMessage } from "@api/MessageUpdater";
import { showNotification } from "@api/Notifications";
import { isPluginEnabled } from "@api/PluginManager";
import { RestAPI } from "@api/RestAPI";
import { definePluginSettings } from "@api/Settings";
import * as Storage from "@api/Storage";
import { ChannelStore, GuildStore, MessageStore, SelectedChannelStore, UserStore } from "@api/Stores";
import { copyToClipboard } from "@utils/clipboard";
import { Devs, EquicordDevs } from "@utils/constants";
import { confirmAction, openModal } from "@utils/modal";
import { showToast } from "@utils/native";
import definePlugin, { OptionType } from "@utils/types";

const LOGS_KEY = "loggedMessages";
const EPHEMERAL = 64;

const BLOCKED_EXTS = new Set([
    "com", "exe", "dll", "ocx", "ps1", "ps1xml", "ps2", "ps2xml", "psc1", "psc2",
    "msh", "msh1", "msh2", "mshxml", "msh1xml", "msh2xml", "js", "jse", "vbs", "vb",
    "vbe", "cmd", "bat", "hta", "inf", "reg", "pif", "scr", "cpl", "scf", "msc", "pol",
    "hlp", "chm", "ws", "wsf", "wsc", "wsh", "jar", "z", "bz2", "cab", "tar", "ace",
    "msi", "msp", "mst", "msu", "ppkg", "bak", "tmp", "ost", "pst", "pkg", "iso", "img",
    "vhd", "vhdx", "application", "lock", "lck", "sln", "cs", "csproj", "resx", "config",
    "resources", "pdb", "manifest", "doc", "dot", "wbk", "xls", "xlt", "xlm", "xla",
    "ppt", "pot", "pps", "ade", "adp", "mdb", "cdb", "mda", "mdn", "mdt", "mdf", "mde",
    "ldb", "wps", "xlsb", "xlam", "xll", "xlw", "ppam",
]);

type LoggedAttachment = {
    filename: string;
    url?: string;
    contentType?: string;
    size?: number;
};

type LoggedEntry = {
    id: string;
    channelId: string;
    guildId?: string;
    authorId?: string;
    author: string;
    content: string;
    kind: "deleted" | "edited";
    editOffset?: number;
    ghostPing?: boolean;
    attachments?: LoggedAttachment[];
    hasEmbeds?: boolean;
    at: number;
};

interface CachedMsg {
    channelId: string;
    guildId?: string;
    authorId?: string;
    author: string;
    bot: boolean;
    webhookId?: string;
    flags: number;
    content: string;
    mentionsMe: boolean;
    attachments: LoggedAttachment[];
    hasEmbeds: boolean;
}

const recentCache = new Map<string, CachedMsg>();
const loggedDeletedIds = new Set<string>();
let didClearOnStartup = false;
let currentChannelId: string | null = null;

function getActiveChannelId(): string | null {
    return SelectedChannelStore.getChannelId() || currentChannelId;
}

function parseIdSet(raw: string): Set<string> {
    const out = new Set<string>();
    for (const part of String(raw || "").split(",")) {
        const s = part.trim();
        if (s) out.add(s);
    }
    return out;
}

function toggleListId(listType: "blacklistedIds" | "whitelistedIds", id: string): "added" | "removed" {
    const opposite = listType === "blacklistedIds" ? "whitelistedIds" : "blacklistedIds";
    const items = [...parseIdSet(settings.store[listType])];
    const oppItems = [...parseIdSet(settings.store[opposite])];

    const idx = items.indexOf(id);
    if (idx !== -1) {
        items.splice(idx, 1);
        settings.store[listType] = items.join(",");
        return "removed";
    }

    const oppIdx = oppItems.indexOf(id);
    if (oppIdx !== -1) {
        oppItems.splice(oppIdx, 1);
        settings.store[opposite] = oppItems.join(",");
    }
    items.push(id);
    settings.store[listType] = items.join(",");
    return "added";
}

function listLabel(listType: "blacklistedIds" | "whitelistedIds", idType: "User" | "Server" | "Channel", id: string | undefined): string {
    const list = listType === "blacklistedIds" ? "Blacklist" : "Whitelist";
    if (!id) return `${list} ${idType}`;
    if (parseIdSet(settings.store[listType === "blacklistedIds" ? "whitelistedIds" : "blacklistedIds"]).has(id)) return `Move ${idType} to ${list}`;
    return parseIdSet(settings.store[listType]).has(id) ? `Remove ${idType} From ${list}` : `${list} ${idType}`;
}

interface TrackedRow {
    channelId: string;
    deleted: boolean;
    signature: string;
}

const pendingEdits: LoggedEntry[] = [];
let editTimer: ReturnType<typeof setTimeout> | undefined;
let cleanupTimer: ReturnType<typeof setTimeout> | undefined;
const rows = new Map<string, TrackedRow>();
const mutedGuilds = new Map<string, number | null>();
const mutedChannels = new Map<string, number | null>();

function muteExpiry(muted: unknown, muteConfig: Record<string, any> | null | undefined): number | null | undefined {
    if (!muted) return undefined;
    const endTime = muteConfig?.end_time;
    if (typeof endTime === "string") {
        const parsed = Date.parse(endTime);
        if (!Number.isNaN(parsed)) return parsed > Date.now() ? parsed : undefined;
    }
    return null;
}

function isMutedIn(map: Map<string, number | null>, id: string | undefined): boolean {
    if (!id) return false;
    const expiry = map.get(id);
    if (expiry === undefined) return false;
    if (expiry !== null && expiry <= Date.now()) {
        map.delete(id);
        return false;
    }
    return true;
}

function recordGuildSettings(entry: Record<string, any>): void {
    if (!entry) return;
    if (typeof entry.guild_id === "string") {
        const expiry = muteExpiry(entry.muted, entry.mute_config);
        if (expiry !== undefined) mutedGuilds.set(entry.guild_id, expiry);
        else mutedGuilds.delete(entry.guild_id);
    }
    if (Array.isArray(entry.channel_overrides)) {
        for (const ov of entry.channel_overrides) {
            if (typeof ov?.channel_id !== "string") continue;
            const expiry = muteExpiry(ov.muted, ov.mute_config);
            if (expiry !== undefined) mutedChannels.set(ov.channel_id, expiry);
            else mutedChannels.delete(ov.channel_id);
        }
    }
}

function editBeforeText(entry: LoggedEntry): string {
    const idx = entry.editOffset ?? entry.content.indexOf(" -> ");
    return idx >= 0 ? entry.content.slice(0, idx) : entry.content;
}

function clearRow(entry: Pick<LoggedEntry, "id" | "channelId" | "kind">): void {
    rows.delete(entry.id);
    updateMessage(entry.channelId, entry.id, {
        __equicordClearMessageLogger: true,
        ...(entry.kind === "deleted" ? { __equicordHidden: true } : {}),
    });
}

function syncRows(logs: LoggedEntry[], changed: LoggedEntry[]): void {
    if (isPluginEnabled("MessageLogger")) {
        rows.clear();
        return;
    }
    const grouped = new Map<string, { channelId: string; deleted: boolean; edits: string[] }>();
    for (const entry of logs) {
        if (!/^\d+$/.test(entry.id)) continue;
        let state = grouped.get(entry.id);
        if (!state) {
            state = { channelId: entry.channelId, deleted: false, edits: [] };
            grouped.set(entry.id, state);
        }
        if (entry.kind === "deleted") {
            state.deleted = true;
        } else {
            state.edits.push(editBeforeText(entry));
        }
    }

    for (const [id, row] of [...rows.entries()]) {
        if (!grouped.has(id)) {
            clearRow({ id, channelId: row.channelId, kind: row.deleted ? "deleted" : "edited" });
        }
    }

    const dirtyIds = new Set<string>();
    for (const entry of changed) {
        if (/^\d+$/.test(entry.id)) dirtyIds.add(entry.id);
    }
    for (const [id, row] of rows) {
        const next = grouped.get(id);
        if (next) {
            const sig = `${next.deleted ? 1 : 0}:${next.edits.slice(-16).join("\0")}`;
            if (sig !== row.signature) dirtyIds.add(id);
        }
    }

    for (const id of dirtyIds) {
        const state = grouped.get(id);
        if (!state) {
            const changedEntry = changed.find(e => e.id === id);
            if (changedEntry?.kind === "deleted") clearRow(changedEntry);
            continue;
        }
        const visibleEdits = state.edits.slice(-16);
        const signature = `${state.deleted ? 1 : 0}:${visibleEdits.join("\0")}`;
        updateMessage(state.channelId, id, {
            __equicordMessageLogger: {
                deleted: state.deleted,
                deleteStyle: "overlay",
                hasHistory: true,
                editLines: visibleEdits.map(text => ({
                    segments: [{ type: "unchanged", text }],
                    suffix: "(edited)",
                })),
            },
        });
        rows.delete(id);
        rows.set(id, { channelId: state.channelId, deleted: state.deleted, signature });
        if (rows.size > 2000) {
            const oldest = rows.entries().next().value;
            if (oldest) {
                clearRow({
                    id: oldest[0],
                    channelId: oldest[1].channelId,
                    kind: oldest[1].deleted ? "deleted" : "edited",
                });
            }
        }
    }
}

function getLogs(): LoggedEntry[] {
    flushLogs();
    return storedLogs();
}

function storedLogs(): LoggedEntry[] {
    const arr = Storage.get<LoggedEntry[]>(LOGS_KEY, []);
    return Array.isArray(arr) ? arr : [];
}

function saveLogs(logs: LoggedEntry[], changed: LoggedEntry[] = [], force = true): void {
    const limit = Number(settings.store.messageLimit) || 0;
    let next = logs;

    const cleanupMins = Number(settings.store.timeBasedCleanupMinutes) || 0;
    if (cleanupMins > 0) {
        const cutoff = Date.now() - cleanupMins * 60_000;
        const preserved = settings.store.preserveCurrentChannel ? getActiveChannelId() : null;
        next = next.filter(e =>
            !e.guildId
            || e.channelId === preserved
            || e.at >= cutoff,
        );
    }

    if (limit > 0 && next.length > limit) {
        next = next.slice(-limit);
    }
    if (!force && next.length === logs.length) return;
    Storage.set(LOGS_KEY, next as unknown as Equicord.Json);
    syncRows(next, changed);
}

function refreshRetention(): void {
    if (cleanupTimer !== undefined) clearTimeout(cleanupTimer);
    cleanupTimer = undefined;
    saveLogs(getLogs(), [], false);
    if (Number(settings.store.timeBasedCleanupMinutes) > 0) cleanupTimer = setTimeout(refreshRetention, 60_000);
}

function clearLogs(): void {
    if (editTimer !== undefined) clearTimeout(editTimer);
    if (deleteTimer !== undefined) clearTimeout(deleteTimer);
    editTimer = deleteTimer = undefined;
    pendingEdits.length = 0;
    for (const [id, { keep, message }] of pendingDeletes) {
        if (keep) clearRow({ id, channelId: message.channelId, kind: "deleted" });
    }
    pendingDeletes.clear();
    recentCache.clear();
    loggedDeletedIds.clear();
    saveLogs([]);
}

function filterAllowedAttachments(attachments: LoggedAttachment[]): LoggedAttachment[] {
    if (!settings.store.saveImages || !attachments.length) return [];
    const maxBytes = Math.max(0, Number(settings.store.attachmentSizeLimitInMegabytes) || 0) * 1024 * 1024;
    const allowedExts = new Set(
        String(settings.store.attachmentFileExtensions || "")
            .split(",")
            .map(s => s.trim().toLowerCase())
            .filter(ext => ext && !BLOCKED_EXTS.has(ext)),
    );
    return attachments.filter(att => {
        if (maxBytes > 0 && typeof att.size === "number" && att.size > maxBytes) return false;
        const dot = att.filename.lastIndexOf(".");
        const ext = dot >= 0 ? att.filename.slice(dot + 1).toLowerCase() : "";
        return ext !== "" && allowedExts.has(ext);
    });
}

function extractCachedFromRaw(data: Record<string, any>): CachedMsg {
    const rawAttachments: Record<string, any>[] = Array.isArray(data.attachments) ? data.attachments : [];
    const attachments: LoggedAttachment[] = rawAttachments.map(a => ({
        filename: String(a?.filename ?? ""),
        url: typeof a?.url === "string" ? a.url : undefined,
        contentType: typeof a?.content_type === "string" ? a.content_type : undefined,
        size: typeof a?.size === "number" ? a.size : undefined,
    }));
    return {
        channelId: String(data.channel_id ?? ""),
        guildId: typeof data.guild_id === "string" ? data.guild_id : undefined,
        authorId: typeof data.author?.id === "string" ? data.author.id : undefined,
        author: String(data.author?.username ?? data.author?.id ?? "unknown"),
        bot: Boolean(data.author?.bot),
        webhookId: typeof data.webhook_id === "string" ? data.webhook_id : undefined,
        flags: Number(data.flags) || 0,
        content: String(data.content ?? ""),
        mentionsMe: doesMentionMe(data),
        attachments,
        hasEmbeds: Array.isArray(data.embeds) && data.embeds.length > 0,
    };
}

function removePermanentLog(messageId: string): number {
    pendingDeletes.delete(messageId);
    const logs = getLogs();
    const next = logs.filter(e => e.id !== messageId);
    const removed = logs.length - next.length;
    if (removed > 0) saveLogs(next);
    recentCache.delete(messageId);
    return removed;
}

function appendLog(entry: LoggedEntry): void {
    if (!settings.store.saveMessages) return;
    pendingEdits.push(entry);
    if (pendingEdits.length >= 256) flushLogs();
    else editTimer ??= setTimeout(flushLogs, 50);
}

function doesMentionMe(data: Record<string, any>): boolean {
    const myId = UserStore.getCurrentUser()?.id;
    if (!myId) return false;
    if (data?.author?.id === myId) return false;
    if (data?.mention_everyone) return true;
    if (Array.isArray(data?.mentions) && data.mentions.some((u: any) => String(u?.id ?? u) === myId)) {
        return true;
    }
    const content = typeof data?.content === "string" ? data.content : "";
    return content.includes(`<@${myId}>`) || content.includes(`<@!${myId}>`);
}

function shouldIgnore(msg: CachedMsg, isGhostPing: boolean): boolean {
    if ((msg.flags & EPHEMERAL) === EPHEMERAL) return true;

    const myId = UserStore.getCurrentUser()?.id;
    if (settings.store.ignoreSelf && myId && msg.authorId === myId) return true;

    const ch = ChannelStore.getChannel(msg.channelId);
    const guildId = msg.guildId ?? (typeof ch?.guild_id === "string" ? ch.guild_id : undefined);
    const isDM = ch?.type === 1 || ch?.type === 3 || guildId === undefined;
    const alwaysLogDM = settings.store.alwaysLogDirectMessages && isDM;

    const whitelisted = parseIdSet(settings.store.whitelistedIds);
    const blacklisted = parseIdSet(settings.store.blacklistedIds);

    const isAuthorW = Boolean(msg.authorId && whitelisted.has(msg.authorId));
    const isAuthorB = Boolean(msg.authorId && blacklisted.has(msg.authorId));
    const isChannelW = whitelisted.has(msg.channelId);
    const isChannelB = blacklisted.has(msg.channelId);
    const isGuildW = Boolean(guildId && whitelisted.has(guildId));
    const isGuildB = Boolean(guildId && blacklisted.has(guildId));

    if (settings.store.ignoreBots && msg.bot && !isAuthorW) return true;
    if (settings.store.ignoreWebhooks && msg.webhookId && !isAuthorW) return true;
    if (isAuthorB || isChannelB || isGuildB) return true;
    if (isGhostPing || alwaysLogDM) return false;

    if (isAuthorW || isChannelW) return false;
    if (settings.store.ignoreMutedGuilds && isMutedIn(mutedGuilds, guildId)) return true;
    const parentId = typeof ch?.parent_id === "string" ? ch.parent_id : undefined;
    const categoryId = ch?.type === 10 || ch?.type === 11 || ch?.type === 12
        ? (typeof ChannelStore.getChannel(parentId ?? "")?.parent_id === "string"
            ? ChannelStore.getChannel(parentId ?? "")!.parent_id
            : parentId)
        : parentId;
    if (settings.store.ignoreMutedCategories && isMutedIn(mutedChannels, categoryId)) return true;
    if (settings.store.ignoreMutedChannels && isMutedIn(mutedChannels, msg.channelId)) return true;

    const activeCh = getActiveChannelId();
    if (settings.store.alwaysLogCurrentChannel && activeCh && msg.channelId === activeCh) {
        return false;
    }
    return !settings.store.cacheMessagesFromServers && guildId != null && !isGuildW;
}

const VALID_QUERY_KEYS = new Set([
    "server", "guild", "channel", "in", "user", "from", "message", "has",
    "before", "after", "around", "near", "during", "status",
]);
const LINK_RE = /[-a-zA-Z0-9@:%._+~#=]{1,256}\.[a-zA-Z0-9()]{1,6}\b([-a-zA-Z0-9()@:%_+.~#?&//=]*)/;

function matchesQueryToken(key: string, value: string, entry: LoggedEntry): boolean {
    const lowerVal = value.toLowerCase();
    switch (key) {
        case "in":
        case "channel": {
            const ch = entry.channelId ? ChannelStore.getChannel(entry.channelId) : undefined;
            return entry.channelId === value || Boolean(ch?.name?.toLowerCase().includes(lowerVal));
        }
        case "message":
            return entry.id === value;
        case "from":
        case "user":
            return entry.authorId === value || entry.author.toLowerCase().includes(lowerVal);
        case "guild":
        case "server": {
            const guildId = entry.guildId ?? (entry.channelId ? ChannelStore.getChannel(entry.channelId)?.guild_id : undefined);
            if (!guildId) return false;
            const guild = GuildStore.getGuild(guildId);
            return guildId === value || Boolean(guild?.name?.toLowerCase().includes(lowerVal));
        }
        case "status":
            if (lowerVal === "ghost" || lowerVal === "ghostping") return Boolean(entry.ghostPing);
            return entry.kind === lowerVal;
        case "before": {
            const ts = Date.parse(value);
            return Number.isFinite(ts) && entry.at < ts;
        }
        case "after": {
            const ts = Date.parse(value);
            return Number.isFinite(ts) && entry.at > ts;
        }
        case "around":
        case "near":
        case "during": {
            const ts = Date.parse(value);
            return Number.isFinite(ts) && Math.abs(entry.at - ts) < 86_400_000;
        }
        case "has": {
            const atts = entry.attachments ?? [];
            switch (lowerVal) {
                case "attachment": return atts.length > 0;
                case "image": return atts.some(a => a.contentType?.startsWith("image"));
                case "video": return atts.some(a => a.contentType?.startsWith("video"));
                case "embed": return Boolean(entry.hasEmbeds);
                case "link": return LINK_RE.test(entry.content);
                default: return false;
            }
        }
        default:
            return false;
    }
}

function filterLogsByQuery(logs: LoggedEntry[], rawQuery: string): LoggedEntry[] {
    const trimmed = rawQuery.trim();
    if (!trimmed) return logs;
    const queries: { key: string; value: string; negate: boolean }[] = [];
    const freeTerms: string[] = [];

    for (const part of trimmed.split(/\s+/)) {
        if (!part) continue;
        const negate = part.startsWith("!");
        const clean = negate ? part.slice(1) : part;
        const colon = clean.indexOf(":");
        if (colon > 0 && colon < clean.length - 1) {
            const key = clean.slice(0, colon).toLowerCase();
            const value = clean.slice(colon + 1);
            if (VALID_QUERY_KEYS.has(key)) {
                queries.push({ key, value, negate });
                continue;
            }
        }
        freeTerms.push(part.toLowerCase());
    }

    const freeText = freeTerms.join(" ");
    return logs.filter(entry => {
        for (const q of queries) {
            const matched = matchesQueryToken(q.key, q.value, entry);
            if (q.negate ? matched : !matched) return false;
        }
        if (freeText && !entry.content.toLowerCase().includes(freeText) && !entry.author.toLowerCase().includes(freeText)) {
            return false;
        }
        return true;
    });
}

type LogTab = "Deleted" | "Edited" | "Ghost Pinged";

function formatTimestamp(ms: number): string {
    const d = new Date(ms);
    if (!Number.isFinite(d.getTime())) return "";
    const hh = String(d.getHours()).padStart(2, "0");
    const mm = String(d.getMinutes()).padStart(2, "0");
    const now = new Date();
    const sameDay = d.getFullYear() === now.getFullYear()
        && d.getMonth() === now.getMonth()
        && d.getDate() === now.getDate();
    if (sameDay) return `${hh}:${mm}`;
    const mo = String(d.getMonth() + 1).padStart(2, "0");
    const dy = String(d.getDate()).padStart(2, "0");
    return `${mo}/${dy}/${d.getFullYear()} ${hh}:${mm}`;
}

function formatWhereFrom(entry: LoggedEntry): string {
    const ch = entry.channelId ? ChannelStore.getChannel(entry.channelId) : undefined;
    const guildId = entry.guildId ?? (typeof ch?.guild_id === "string" ? ch.guild_id : undefined);
    const guild = guildId ? GuildStore.getGuild(guildId) : undefined;
    if (ch?.type === 1) return `From ${entry.author}'s DMs`;
    if (ch?.type === 3 && ch?.name) return `From ${ch.name} Group DM`;
    if (ch?.name && guild?.name) return `From ${ch.name} in ${guild.name}`;
    if (ch?.name) return `From #${ch.name}`;
    if (guild?.name) return `From ${guild.name}`;
    return entry.channelId ? `From <#${entry.channelId}>` : "";
}

function isGroupStart(curr: LoggedEntry, prev: LoggedEntry | undefined): boolean {
    if (!prev) return true;
    if (curr.id === prev.id) return true;
    if ((curr.authorId || curr.author) !== (prev.authorId || prev.author)) return true;
    return Math.abs(curr.at - prev.at) >= 5 * 60_000;
}

function openLogsModal(filterOrQuery?: string | { channelId?: string; userId?: string; guildId?: string }): void {
    let initialQuery = "";
    if (typeof filterOrQuery === "string") {
        initialQuery = filterOrQuery;
    } else if (filterOrQuery) {
        const parts: string[] = [];
        if (filterOrQuery.guildId) parts.push(`server:${filterOrQuery.guildId}`);
        if (filterOrQuery.channelId) parts.push(`channel:${filterOrQuery.channelId}`);
        if (filterOrQuery.userId) parts.push(`user:${filterOrQuery.userId}`);
        initialQuery = parts.join(" ");
    }

    let currentTab: LogTab = initialQuery.startsWith("message:") ? "Edited" : "Deleted";
    let query = initialQuery;
    let sortNewest = Boolean(settings.store.sortNewest);
    let numDisplayed = Math.max(Number(settings.store.messagesToDisplayAtOnceInLogs) || 100, 1);

    const getVisibleForState = () => {
        const all = getLogs();
        const queried = filterLogsByQuery(all, query);
        const tabFiltered = queried.filter(e => {
            if (currentTab === "Ghost Pinged") return Boolean(e.ghostPing);
            if (currentTab === "Edited") return e.kind === "edited";
            return e.kind === "deleted" && !e.ghostPing;
        });
        const ordered = sortNewest ? [...tabFiltered].reverse() : tabFiltered;
        return {
            allCount: all.length,
            totalMatching: queried.length,
            statusTotal: ordered.length,
            visible: ordered.slice(0, numDisplayed),
        };
    };

    const buildView = () => {
        const { allCount, totalMatching, statusTotal, visible } = getVisibleForState();
        const listChildren: Equicord.UiNode[] = [];

        if (allCount === 0 || (totalMatching === 0 && !query.trim())) {
            listChildren.push({
                type: "stack",
                gap: 10,
                align: "center",
                paddingY: 40,
                children: [
                    { type: "text", text: "Empty eh", size: 16, weight: 600, color: "text" },
                    { type: "button", id: "mle-empty-import", label: "Import Logs", variant: "primary", action: "import-logs" },
                ],
            });
        } else if (visible.length === 0) {
            const suggestions: Record<LogTab, [string, string]> = {
                "Deleted": ["Edited", "Ghost Pinged"],
                "Edited": ["Ghost Pinged", "Deleted"],
                "Ghost Pinged": ["Deleted", "Edited"],
            };
            const [nextTab, lastTab] = suggestions[currentTab];
            listChildren.push({
                type: "stack",
                gap: 6,
                align: "center",
                paddingY: 40,
                children: [
                    { type: "text", text: `No results in ${currentTab}.`, size: 15, weight: 600, color: "text" },
                    { type: "text", text: `Maybe try ${nextTab} or ${lastTab}`, size: 14, color: "muted" },
                ],
            });
        } else {
            for (let i = 0; i < visible.length; i++) {
                const entry = visible[i];
                const groupStart = isGroupStart(entry, visible[i - 1]);
                const where = settings.store.ShowWhereMessageIsFrom ? formatWhereFrom(entry) : "";
                const isDeleted = entry.kind === "deleted" || Boolean(entry.ghostPing);
                const contentNodes: Equicord.UiNode[] = [];

                if (entry.kind === "edited" && entry.content.includes(" -> ")) {
                    const idx = entry.editOffset ?? entry.content.indexOf(" -> ");
                    const before = entry.content.slice(0, idx);
                    const after = entry.content.slice(idx + 4);
                    if (before) {
                        contentNodes.push({ type: "text", text: before, size: 13, color: "muted" });
                    }
                    contentNodes.push({ type: "text", text: after || "(empty)", size: 14, color: "text" });
                } else {
                    contentNodes.push({
                        type: "text",
                        text: entry.content || (entry.attachments?.length ? `[${entry.attachments.length} attachment(s)]` : "(empty)"),
                        size: 14,
                        color: isDeleted ? "danger" : "text",
                    });
                }

                if (where) {
                    contentNodes.push({
                        type: "text",
                        text: where,
                        size: 13,
                        color: "text",
                    });
                }

                if (groupStart) {
                    listChildren.push({
                        type: "row",
                        align: "start",
                        gap: 12,
                        paddingX: 8,
                        paddingY: 6,
                        radius: 6,
                        hover: true,
                        children: [
                            { type: "avatar", userId: entry.authorId, name: entry.author, size: 40 },
                            {
                                type: "stack",
                                gap: 3,
                                flexGrow: 1,
                                children: [
                                    {
                                        type: "row",
                                        gap: 8,
                                        align: "center",
                                        children: [
                                            { type: "text", text: entry.author, size: 15, weight: 600, color: isDeleted ? "#f26c6c" : "text" },
                                            { type: "text", text: formatTimestamp(entry.at), size: 12, color: "muted" },
                                        ],
                                    },
                                    ...contentNodes,
                                ],
                            },
                        ],
                    });
                } else {
                    listChildren.push({
                        type: "row",
                        align: "start",
                        gap: 12,
                        paddingX: 8,
                        paddingY: 2,
                        radius: 6,
                        hover: true,
                        children: [
                            { type: "stack", width: 40, flexShrink: 0, children: [] },
                            {
                                type: "stack",
                                gap: 3,
                                flexGrow: 1,
                                children: contentNodes,
                            },
                        ],
                    });
                }
            }

            if (visible.length < statusTotal) {
                listChildren.push({
                    type: "row",
                    justify: "center",
                    paddingY: 8,
                    children: [
                        { type: "button", id: "mle-load-more", label: "Load More", variant: "secondary", size: "small", action: "load-more" },
                    ],
                });
            }
        }

        const body: Equicord.UiNode = {
            type: "stack",
            gap: 12,
            children: [
                {
                    type: "tabs",
                    active: currentTab,
                    action: "tab",
                    items: [
                        { id: "Deleted", label: "Deleted" },
                        { id: "Edited", label: "Edited" },
                        { id: "Ghost Pinged", label: "Ghost Pinged" },
                    ],
                },
                {
                    type: "input",
                    id: "mle-filter-input",
                    value: query,
                    placeholder: "Filter Messages",
                    action: "filter",
                },
                {
                    type: "scroll",
                    id: "mle-messages-scroll",
                    height: 340,
                    gap: 4,
                    paddingY: 4,
                    children: listChildren,
                },
            ],
        };

        const footer: Equicord.CustomModalFooterButton[] = [
            {
                id: "mle-sort",
                label: `Sort ${sortNewest ? "Oldest First" : "Newest First"}`,
                variant: "secondary",
                action: "toggle-sort",
            },
            {
                id: "mle-clear-visible",
                label: "Clear Visible Logs",
                variant: "danger_secondary",
                disabled: visible.length === 0,
                action: "clear-visible",
            },
            {
                id: "mle-clear-all",
                label: "Clear All Logs",
                variant: "danger",
                disabled: allCount === 0,
                action: "clear-all",
            },
        ];

        return { body, footer };
    };

    const initial = buildView();
    const modal = openModal({
        title: "",
        size: "lg",
        body: initial.body,
        footer: initial.footer,
        onAction(action, value) {
            if (action.startsWith("tab:")) {
                const next = action.slice(4) as LogTab;
                if (next === "Deleted" || next === "Edited" || next === "Ghost Pinged") {
                    currentTab = next;
                    numDisplayed = Math.max(Number(settings.store.messagesToDisplayAtOnceInLogs) || 100, 1);
                    modal.update(buildView());
                }
                return;
            }
            if (action === "filter") {
                query = String(value ?? "");
                modal.update(buildView());
                return;
            }
            if (action === "toggle-sort") {
                sortNewest = !sortNewest;
                settings.store.sortNewest = sortNewest;
                modal.update(buildView());
                return;
            }
            if (action === "load-more") {
                numDisplayed += Math.max(Number(settings.store.messagesToDisplayAtOnceInLogs) || 100, 1);
                modal.update(buildView());
                return;
            }
            if (action === "import-logs") {
                void handleImportLogs().then(() => modal.update(buildView()));
                return;
            }
            if (action === "clear-visible") {
                const { visible } = getVisibleForState();
                if (!visible.length) return;
                const ids = new Set(visible.map(e => `${e.id}:${e.kind}:${e.at}`));
                const next = getLogs().filter(e => !ids.has(`${e.id}:${e.kind}:${e.at}`));
                saveLogs(next);
                showToast?.(`Cleared ${visible.length} visible log(s).`, "success");
                modal.update(buildView());
                return;
            }
            if (action === "clear-all") {
                clearLogs();
                showToast?.("Cleared all message logs.", "success");
                modal.update(buildView());
            }
        },
    });
}

async function handleImportLogs(): Promise<void> {
    try {
        const raw = await pickJson();
        if (!raw) return;
        const parsed = JSON.parse(raw);
        const incoming: any[] = Array.isArray(parsed)
            ? parsed
            : Array.isArray(parsed?.messages)
                ? parsed.messages
                : [];
        if (!incoming.length) {
            showToast?.("No log entries found in selected JSON file.", "warning");
            return;
        }
        const existing = getLogs();
        const existingKeys = new Set(existing.map(e => `${e.id}:${e.kind}:${e.at}`));
        let imported = 0;
        for (const item of incoming) {
            const msg = item?.message ?? item;
            const id = String(msg?.id ?? item?.message_id ?? "");
            if (!id) continue;
            const kind = msg?.kind === "edited" || item?.status === "EDITED" ? "edited" : "deleted";
            const attachments = Array.isArray(msg?.attachments)
                ? msg.attachments
                    .filter((a: any) => a && typeof a.filename === "string")
                    .map((a: any) => ({
                        filename: a.filename,
                        ...(typeof a.url === "string" ? { url: a.url } : {}),
                        ...(typeof a.contentType === "string" ? { contentType: a.contentType } : {}),
                        ...(typeof a.size === "number" ? { size: a.size } : {}),
                    }))
                : undefined;
            const entry: LoggedEntry = {
                id,
                channelId: String(msg?.channelId ?? msg?.channel_id ?? ""),
                guildId: msg?.guildId ?? msg?.guild_id,
                authorId: msg?.authorId ?? msg?.author?.id,
                author: typeof msg?.author === "string" ? msg.author : String(msg?.author?.username ?? "unknown"),
                content: String(msg?.content ?? ""),
                kind,
                ...(kind === "edited" && typeof msg?.editOffset === "number" && msg.editOffset >= 0 ? { editOffset: msg.editOffset } : {}),
                ...(msg?.ghostPing ? { ghostPing: true } : {}),
                ...(attachments?.length ? { attachments } : {}),
                ...(msg?.hasEmbeds ? { hasEmbeds: true } : {}),
                at: typeof msg?.at === "number" ? msg.at : Date.now(),
            };
            const key = `${entry.id}:${entry.kind}:${entry.at}`;
            if (!existingKeys.has(key)) {
                existing.push(entry);
                existingKeys.add(key);
                imported++;
            }
        }
        saveLogs(existing);
        showToast?.(`Imported ${imported} message log(s).`, "success");
    } catch {
        showToast?.("Failed to import logs: invalid JSON file.", "danger");
    }
}

async function handleExportLogs(): Promise<void> {
    const logs = getLogs();
    const payload = JSON.stringify(logs, null, 2);
    try {
        const saved = await saveJson("message-logger-logs.json", payload);
        if (saved) {
            showToast?.(`Exported ${logs.length} log(s) to JSON file.`, "success");
            return;
        }
    } catch {
        // Fallback to clipboard below
    }
    copyToClipboard?.(payload);
    showToast?.(`Copied ${logs.length} log(s) to clipboard.`, "info");
}

const settings = definePluginSettings({
    saveMessages: {
        default: true,
        type: OptionType.BOOLEAN,
        description: "Whether to save the deleted and edited messages.",
    },
    saveImages: {
        type: OptionType.BOOLEAN,
        description: "Save deleted attachments.",
        default: false,
    },
    sortNewest: {
        default: true,
        type: OptionType.BOOLEAN,
        description: "Sort logs by newest.",
    },
    cacheMessagesFromServers: {
        default: false,
        type: OptionType.BOOLEAN,
        description:
            "Usually message logger only logs from whitelisted ids and dms, enabling this would mean it would log messages from all servers as well. Note that this may cause the cache to exceed its limit, resulting in some messages being missed. If you are in a lot of servers, this may significantly increase the chances of messages being logged, which can result in a large message record and the inclusion of irrelevant messages.",
    },
    ignoreBots: {
        type: OptionType.BOOLEAN,
        description: "Whether to ignore messages by bots",
        default: false,
    },
    ignoreWebhooks: {
        type: OptionType.BOOLEAN,
        description: "Whether to ignore messages by webhooks",
        default: false,
    },
    ignoreSelf: {
        type: OptionType.BOOLEAN,
        description: "Whether to ignore messages by yourself",
        default: false,
    },
    ignoreMutedGuilds: {
        default: false,
        type: OptionType.BOOLEAN,
        description: "Messages in muted guilds will not be logged. Whitelisted users/channels in muted guilds will still be logged.",
    },
    ignoreMutedCategories: {
        default: false,
        type: OptionType.BOOLEAN,
        description: "Messages in channels belonging to muted categories will not be logged. Whitelisted users/channels in muted guilds will still be logged.",
    },
    ignoreMutedChannels: {
        default: false,
        type: OptionType.BOOLEAN,
        description: "Messages in muted channels will not be logged. Whitelisted users/channels in muted guilds will still be logged.",
    },
    alwaysLogDirectMessages: {
        default: true,
        type: OptionType.BOOLEAN,
        description: "Always log DMs",
    },
    alwaysLogCurrentChannel: {
        default: true,
        type: OptionType.BOOLEAN,
        description: "Always log current selected channel. Blacklisted channels/users will still be ignored.",
    },
    permanentlyRemoveLogByDefault: {
        default: false,
        type: OptionType.BOOLEAN,
        description: "Vencord's base MessageLogger remove log button wiil delete logs permanently",
    },
    hideMessageFromMessageLoggers: {
        default: false,
        type: OptionType.BOOLEAN,
        description: "When enabled, a context menu button will be added to messages to allow you to delete messages without them being logged by other loggers. Might not be safe, use at your own risk.",
    },
    ShowLogsButton: {
        default: true,
        type: OptionType.BOOLEAN,
        description: "Toggle to whenever show the toolbox or not",
        restartNeeded: true,
    },
    ShowWhereMessageIsFrom: {
        default: false,
        type: OptionType.BOOLEAN,
        description: "Show message channel/author name and server name",
    },
    messagesToDisplayAtOnceInLogs: {
        default: 100,
        type: OptionType.NUMBER,
        description: "Number of messages to display at once in logs & number of messages to load when loading more messages in logs.",
    },
    hideMessageFromMessageLoggersDeletedMessage: {
        default: "redacted eh",
        type: OptionType.STRING,
        description: "The message content to replace the message with when using the hide message from message loggers feature.",
    },
    messageLimit: {
        onChange: () => refreshRetention(),
        default: 200,
        type: OptionType.NUMBER,
        description: "Maximum number of messages to save. Older messages are deleted when the limit is reached. 0 means there is no limit",
    },
    attachmentSizeLimitInMegabytes: {
        default: 12,
        type: OptionType.NUMBER,
        description: "Maximum size of an attachment in megabytes to save. Attachments larger than this size will not be saved.",
    },
    attachmentFileExtensions: {
        default: "png,jpg,jpeg,gif,webp,mp4,webm,mp3,ogg,wav",
        type: OptionType.STRING,
        description: "Comma separated list of file extensions to save. Attachments with file extensions not in this list will not be saved.",
        onChange(value: string) {
            if (!value) return;
            const exts = value.split(",").map(ext => ext.trim().toLowerCase()).filter(Boolean);
            const invalid = exts.filter(ext => BLOCKED_EXTS.has(ext));
            if (invalid.length > 0) {
                const cleaned = exts.filter(ext => !BLOCKED_EXTS.has(ext)).join(",");
                settings.store.attachmentFileExtensions = cleaned;
                showToast?.(`Rejected blocked extensions: ${invalid.join(", ")}`, "warning");
            }
        },
    },
    cacheLimit: {
        default: 1000,
        type: OptionType.NUMBER,
        description: "Maximum number of messages to store in the cache. Older messages are deleted when the limit is reached. This helps reduce memory usage and improve performance. 0 means there is no limit",
    },
    timeBasedCleanupMinutes: {
        onChange: () => refreshRetention(),
        default: 0,
        type: OptionType.NUMBER,
        description: "Automatically remove messages from servers that are older than this many minutes. Set to 0 to disable time-based cleanup.",
    },
    preserveCurrentChannel: {
        onChange: () => refreshRetention(),
        default: true,
        type: OptionType.BOOLEAN,
        description: "When enabled, messages in your currently selected channel are not affected by time-based cleanup.",
    },
    whitelistedIds: {
        default: "",
        type: OptionType.STRING,
        description: "Server, channel, or user IDs to always show in message log.",
    },
    blacklistedIds: {
        default: "",
        type: OptionType.STRING,
        description: "Server, channel, or user IDs to never show in message log.",
    },
    imageCacheDir: {
        type: OptionType.COMPONENT,
        description: "Select saved images directory",
        render(): Equicord.UiNode {
            return { type: "text", text: "Image cache stored in Equicord data directory.", size: 12, color: "muted" };
        },
    },
    logsDir: {
        type: OptionType.COMPONENT,
        description: "Select logs directory",
        render(): Equicord.UiNode {
            return { type: "text", text: "Message logs stored in Equicord plugin storage.", size: 12, color: "muted" };
        },
    },
    importLogs: {
        type: OptionType.COMPONENT,
        description: "Import Logs From File",
        render(): Equicord.UiNode {
            return { type: "button", id: "mle-import", label: "Import Logs", icon: "icons/Upload.svg", variant: "secondary", action: "import" };
        },
        onAction(action: string) {
            if (action === "import") void handleImportLogs();
        },
    },
    exportLogs: {
        type: OptionType.COMPONENT,
        description: "Export Logs From IndexedDB",
        render(): Equicord.UiNode {
            return { type: "button", id: "mle-export", label: "Export Logs", icon: "icons/Download.svg", variant: "secondary", action: "export" };
        },
        onAction(action: string) {
            if (action === "export") void handleExportLogs();
        },
    },
    clearLogsOnRestart: {
        type: OptionType.BOOLEAN,
        description: "Clear logs when Discord restarts.",
        default: false,
        restartNeeded: true,
    },
    openLogs: {
        type: OptionType.COMPONENT,
        description: "Open Logs",
        render(): Equicord.UiNode {
            return { type: "button", id: "mle-open", label: `Open Logs (${getLogs().length})`, icon: "icons/PaperClock.svg", variant: "primary", action: "open" };
        },
        onAction(action: string) {
            if (action === "open") openLogsModal();
        },
    },
    openImageCacheFolder: {
        type: OptionType.COMPONENT,
        description: "Opens the image cache directory",
        render(): Equicord.UiNode {
            return { type: "button", id: "mle-img-dir", label: "Open Image Cache Folder", icon: "icons/Folder.svg", variant: "secondary", action: "open-img-dir" };
        },
        onAction(action: string) {
            if (action === "open-img-dir") showToast?.("Image cache is managed in the Equicord data directory.", "info");
        },
    },
    clearLogs: {
        type: OptionType.COMPONENT,
        description: "Clear Logs",
        render(): Equicord.UiNode {
            return { type: "button", id: "mle-clear", label: "Clear Logs", icon: "icons/Trash.svg", variant: "danger", action: "clear" };
        },
        onAction(action: string) {
            if (action === "clear") {
                confirmAction({
                    title: "Clear Message Logs",
                    body: `Are you sure you want to permanently clear all ${getLogs().length} logged message(s)?`,
                    confirmText: "Clear Logs",
                    onConfirm() {
                        clearLogs();
                        showToast?.("Cleared MessageLoggerEnhanced logs.", "success");
                    },
                });
            }
        },
    },
});

const pendingDeletes = new Map<string, { message: CachedMsg; keep: boolean }>();
let deleteTimer: ReturnType<typeof setTimeout> | undefined;

function cacheMessage(id: string, message: CachedMsg): void {
    if (!message.channelId || (message.flags & EPHEMERAL)) return;
    recentCache.set(id, message);
    const limit = Number(settings.store.cacheLimit);
    while (limit >= 1 && recentCache.size > limit) recentCache.delete(recentCache.keys().next().value!);
}

function captureDelete(id: string, channelId?: string, before = false): boolean {
    if (!channelId || !id || pendingDeletes.size >= 4000) return false;
    const pending = pendingDeletes.get(id);
    if (pending) return pending.keep && pending.message.channelId === channelId;
    if (loggedDeletedIds.has(id)) {
        const row = rows.get(id);
        return Boolean(row?.deleted && row.channelId === channelId);
    }
    const standalone = before && !isPluginEnabled("MessageLogger") && settings.store.saveMessages;
    const cached = recentCache.get(id);
    const fromStore = standalone || !cached ? MessageStore.getMessage(channelId, id) : undefined;
    const prev = fromStore ? extractCachedFromRaw(fromStore) : cached;
    if (!prev || prev.channelId !== channelId || shouldIgnore(prev, prev.mentionsMe)) return false;
    recentCache.delete(id);
    const keep = Boolean(standalone && fromStore);
    pendingDeletes.set(id, { message: prev, keep });
    deleteTimer ??= setTimeout(flushLogs, 0);
    return keep;
}

function flushLogs(reconnecting = false): void {
    if (editTimer !== undefined) clearTimeout(editTimer);
    if (deleteTimer !== undefined) clearTimeout(deleteTimer);
    editTimer = deleteTimer = undefined;
    if (!pendingDeletes.size && !pendingEdits.length) return;
    const entries = pendingEdits.splice(0);
    const kept = reconnecting ? [] : entries.slice();
    for (const [id, { message, keep }] of pendingDeletes) {
        pendingDeletes.delete(id);
        const entry = recordDelete(id, message);
        entries.push(entry);
        if (keep && !reconnecting) kept.push(entry);
    }
    if (settings.store.saveMessages) {
        saveLogs(storedLogs().concat(entries), kept);
    } else {
        for (const row of kept) if (row.kind === "deleted") clearRow(row);
    }
}

function resetSession(reconnecting = false): void {
    // READY has already dropped native overrides for the previous session.
    if (reconnecting) rows.clear();
    flushLogs(reconnecting);
    for (const [id, row] of [...rows.entries()]) {
        clearRow({ id, channelId: row.channelId, kind: row.deleted ? "deleted" : "edited" });
    }
    if (!reconnecting) {
        mutedGuilds.clear();
        mutedChannels.clear();
    }
    recentCache.clear();
    loggedDeletedIds.clear();
    currentChannelId = null;
}

function recordDelete(id: string, prev: CachedMsg): LoggedEntry {
    loggedDeletedIds.add(id);
    if (loggedDeletedIds.size > 4000) {
        const oldest = loggedDeletedIds.values().next().value;
        if (oldest !== undefined) loggedDeletedIds.delete(oldest);
    }

    const savedAttachments = filterAllowedAttachments(prev.attachments);
    if (prev.mentionsMe) {
        showNotification({ title: "Ghost Ping Detected", body: "A message mentioning you was deleted.", noPersist: true });
    }
    return {
        id,
        channelId: prev.channelId,
        guildId: prev.guildId,
        authorId: prev.authorId,
        author: prev.author,
        content: prev.content,
        kind: "deleted",
        ...(prev.mentionsMe ? { ghostPing: true } : {}),
        ...(savedAttachments.length ? { attachments: savedAttachments } : {}),
        ...(prev.hasEmbeds ? { hasEmbeds: true } : {}),
        at: Date.now(),
    };
}

function buildSubmenu(scopes: readonly ("server" | "channel" | "user")[], includeMessageActions = false, context?: Equicord.ContextMenuContext): Equicord.ContextMenuChildItem[] {
    const items: Equicord.ContextMenuChildItem[] = [
        {
            id: "mle-open-logs",
            label: "Open Logs",
            onClick() {
                openLogsModal("");
            },
        },
    ];
    if (scopes.includes("user")) {
        items.push({
            id: "mle-open-user-logs",
            label: "Open Logs For User",
            requires: "user",
            onClick(event) {
                openLogsModal(event.userId ? `user:${event.userId}` : "");
            },
        });
    }
    if (scopes.includes("server")) {
        items.push({
            id: "mle-open-server-logs",
            label: "Open Logs For Server",
            requires: "guild",
            onClick(event) {
                openLogsModal(event.guildId ? `server:${event.guildId}` : "");
            },
        });
    }
    if (scopes.includes("channel")) {
        items.push({
            id: "mle-open-channel-logs",
            label: "Open Logs For Channel",
            requires: "channel",
            onClick(event) {
                openLogsModal(event.channelId ? `channel:${event.channelId}` : "");
            },
        });
    }

    items.push({ type: "separator" });

    if (scopes.includes("user")) {
        items.push(
            {
                id: "mle-blacklist-user",
                label: listLabel("blacklistedIds", "User", context?.userId),
                requires: "user",
                onClick(event) {
                    if (!event.userId) return;
                    const res = toggleListId("blacklistedIds", event.userId);
                    showToast?.(`User ${res === "added" ? "added to" : "removed from"} MessageLogger blacklist.`, "info");
                },
            },
            {
                id: "mle-whitelist-user",
                label: listLabel("whitelistedIds", "User", context?.userId),
                requires: "user",
                onClick(event) {
                    if (!event.userId) return;
                    const res = toggleListId("whitelistedIds", event.userId);
                    showToast?.(`User ${res === "added" ? "added to" : "removed from"} MessageLogger whitelist.`, "info");
                },
            },
        );
    }
    if (scopes.includes("server")) {
        items.push(
            {
                id: "mle-blacklist-server",
                label: listLabel("blacklistedIds", "Server", context?.guildId),
                requires: "guild",
                onClick(event) {
                    if (!event.guildId) return;
                    const res = toggleListId("blacklistedIds", event.guildId);
                    showToast?.(`Server ${res === "added" ? "added to" : "removed from"} MessageLogger blacklist.`, "info");
                },
            },
            {
                id: "mle-whitelist-server",
                label: listLabel("whitelistedIds", "Server", context?.guildId),
                requires: "guild",
                onClick(event) {
                    if (!event.guildId) return;
                    const res = toggleListId("whitelistedIds", event.guildId);
                    showToast?.(`Server ${res === "added" ? "added to" : "removed from"} MessageLogger whitelist.`, "info");
                },
            },
        );
    }
    if (scopes.includes("channel")) {
        items.push(
            {
                id: "mle-blacklist-channel",
                label: listLabel("blacklistedIds", "Channel", context?.channelId),
                requires: "channel",
                onClick(event) {
                    if (!event.channelId) return;
                    const res = toggleListId("blacklistedIds", event.channelId);
                    showToast?.(`Channel ${res === "added" ? "added to" : "removed from"} MessageLogger blacklist.`, "info");
                },
            },
            {
                id: "mle-whitelist-channel",
                label: listLabel("whitelistedIds", "Channel", context?.channelId),
                requires: "channel",
                onClick(event) {
                    if (!event.channelId) return;
                    const res = toggleListId("whitelistedIds", event.channelId);
                    showToast?.(`Channel ${res === "added" ? "added to" : "removed from"} MessageLogger whitelist.`, "info");
                },
            },
        );
    }

    if (includeMessageActions) {
        items.push(
            { type: "separator" },
            {
                id: "mle-remove-message",
                label: "Remove Message (Permanent)",
                danger: true,
                requires: "message-history",
                onClick(event) {
                    if (!event.messageId) return;
                    const mid = String(event.messageId);
                    const loggedEntry = getLogs().find(e => e.id === mid && e.kind === "deleted");
                    const cid = event.channelId ? String(event.channelId) : loggedEntry?.channelId;
                    const wasTracked = !isPluginEnabled("MessageLogger") && rows.has(mid);
                    const removed = removePermanentLog(mid);
                    if (cid && !wasTracked) {
                        updateMessage(cid, mid, {
                            ...(loggedEntry?.kind === "deleted" ? { __equicordHidden: true } : {}),
                            __equicordClearMessageLogger: true,
                        });
                    }
                    showToast?.(
                        removed > 0 ? `Permanently removed ${removed} log entry(ies).` : "Removed message from chat.",
                        removed > 0 ? "success" : "info",
                    );
                },
            },
        );
        const msg = context?.channelId && context.messageId ? MessageStore.getMessage(context.channelId, context.messageId) : undefined;
        const ownLiveMessage = !context?.messageId || (!loggedDeletedIds.has(context.messageId) && (!msg || msg.author?.id === UserStore.getCurrentUser()?.id));
        if (settings.store.hideMessageFromMessageLoggers && ownLiveMessage) {
            items.push({
                id: "mle-hide-from-loggers",
                label: "Delete Message (Hide From Message Loggers)",
                danger: true,
                requires: "message",
                async onClick(event) {
                    if (!event.channelId || !event.messageId) return;
                    const myId = UserStore.getCurrentUser()?.id;
                    const existing = MessageStore.getMessage(event.channelId, event.messageId);
                    if (myId && existing?.author?.id && existing.author.id !== myId) {
                        showToast?.("You can only hide your own messages from message loggers.", "warning");
                        return;
                    }
                    try {
                        await RestAPI.del({ url: `/channels/${event.channelId}/messages/${event.messageId}` });
                        await RestAPI.post({
                            url: `/channels/${event.channelId}/messages`,
                            body: {
                                content: settings.store.hideMessageFromMessageLoggersDeletedMessage || "redacted eh",
                                tts: false,
                                nonce: event.messageId,
                            },
                        });
                        showToast?.("Deleted and replaced message via nonce.", "success");
                    } catch {
                        showToast?.("Failed to hide message from message loggers.", "danger");
                    }
                },
            });
        }
    }
    return items;
}

definePlugin({
    name: "MessageLoggerEnhanced",
    description: "Improves MessageLogger with edited message history, ghost ping detection and more",
    tags: ["Chat", "Servers"],
    authors: [Devs.Aria, EquicordDevs.keircn],
    settings,

    toolboxActions: {
        "Message Logger"() {
            openLogsModal();
        },
    },

    headerBarButton: {
        icon: "icons/PaperClock.svg",
        render: () => settings.store.ShowLogsButton ? {
            icon: "icons/PaperClock.svg",
            label: "Message Logs",
            tooltip: "Open Logs",
            onClick() {
                openLogsModal();
            },
        } : null,
    },

    contextMenus: {
        "channel-context": (children, context) => {
            children.push([{ id: "message-logger", label: "Message Logger", children: buildSubmenu(["server", "channel"], false, context) }]);
        },
        "guild-context": (children, context) => {
            children.push([{ id: "message-logger", label: "Message Logger", children: buildSubmenu(["server"], false, context) }]);
        },
        "user-context": (children, context) => {
            children.push([{ id: "message-logger", label: "Message Logger", children: buildSubmenu(["user"], false, context) }]);
        },
        "gdm-context": (children, context) => {
            children.push([{ id: "message-logger", label: "Message Logger", children: buildSubmenu(["channel"], false, context) }]);
        },
        message: (children, context) => {
            children.push([{ id: "message-logger", label: "Message Logger", children: buildSubmenu(["user", "channel"], true, context) }]);
        },
    },

    start() {
        if (settings.store.clearLogsOnRestart && !didClearOnStartup) {
            clearLogs();
            didClearOnStartup = true;
        }
        refreshRetention();
    },

    onReady() {
        resetSession(true);
    },

    stop() {
        resetSession();
        if (cleanupTimer !== undefined) clearTimeout(cleanupTimer);
        cleanupTimer = undefined;
    },

    onBeforeRestRequest(req) {
        if (req.method !== "GET") return;
        const m = req.url.match(/^\/channels\/(\d+)\/messages(?:\?|$)/);
        if (m && !/[?&]limit=1(?:&|$)/.test(req.url)) currentChannelId = m[1];
    },

    gatewayBefore: {
        MESSAGE_UPDATE(data: Record<string, any>) {
            const id = data?.id ? String(data.id) : "";
            if (!id || recentCache.has(id) || typeof data?.channel_id !== "string") return;
            const fromStore = MessageStore.getMessage(data.channel_id, id);
            if (fromStore) cacheMessage(id, extractCachedFromRaw(fromStore));
        },
        MESSAGE_DELETE(data: Record<string, any>) {
            const id = data?.id ? String(data.id) : "";
            const channelId = typeof data?.channel_id === "string" ? data.channel_id : undefined;
            if (captureDelete(id, channelId, true)) return false;
        },
        "equicord:local-message-delete"(data: { id?: string; channelId?: string }) {
            if (typeof data?.id === "string" && captureDelete(data.id, data.channelId, true)) return false;
        },
        MESSAGE_DELETE_BULK(data: { ids?: string[]; channel_id?: string }) {
            if (!Array.isArray(data?.ids) || data.ids.length > 100) return;
            const remaining = data.ids.filter(id => typeof id !== "string" || !captureDelete(id, data.channel_id, true));
            if (remaining.length === data.ids.length) return;
            return remaining.length ? { ...data, ids: remaining } : false;
        },
    },

    gateway: {
        READY(data: Record<string, any>) {
            mutedGuilds.clear();
            mutedChannels.clear();
            const entries = Array.isArray(data?.user_guild_settings)
                ? data.user_guild_settings
                : Array.isArray(data?.user_guild_settings?.entries)
                    ? data.user_guild_settings.entries
                    : [];
            for (const entry of entries) recordGuildSettings(entry);
        },
        USER_GUILD_SETTINGS_UPDATE(entry: Record<string, any>) {
            recordGuildSettings(entry);
        },
        "equicord:extension-click"(event: { slot?: string; messageId?: string }) {
            if (event.slot === "message_edit_history" && event.messageId && rows.has(event.messageId)
                && !isPluginEnabled("MessageLogger")) openLogsModal(`message:${event.messageId}`);
        },
        MESSAGE_CREATE(data: Record<string, any>) {
            const id = data?.id ? String(data.id) : "";
            if (!id) return;

            const guildId = typeof data.guild_id === "string" ? data.guild_id : undefined;
            const channelId = String(data.channel_id ?? "");
            const authorId = typeof data.author?.id === "string" ? data.author.id : undefined;
            const whitelisted = parseIdSet(settings.store.whitelistedIds);
            const isAuthorWhitelisted = Boolean(authorId && whitelisted.has(authorId));

            if (!settings.store.cacheMessagesFromServers && guildId != null) {
                const isWhitelisted = whitelisted.has(channelId)
                    || isAuthorWhitelisted
                    || whitelisted.has(guildId);
                const activeCh = getActiveChannelId();
                const isCurrent = Boolean(settings.store.alwaysLogCurrentChannel && activeCh && activeCh === channelId);
                if (!isWhitelisted && !isCurrent && !doesMentionMe(data)) return;
            }

            if (settings.store.ignoreBots && data?.author?.bot && !isAuthorWhitelisted) return;
            if (settings.store.ignoreWebhooks && data?.webhook_id && !isAuthorWhitelisted) return;

            cacheMessage(id, extractCachedFromRaw(data));
        },
        MESSAGE_UPDATE(data: Record<string, any>) {
            const id = typeof data?.id === "string" ? data.id : "";
            const prev = recentCache.get(id);
            if (!prev || prev.channelId !== data.channel_id) return;
            const previous = prev.content;
            if (typeof data.flags === "number") prev.flags = data.flags;
            if (prev.flags & EPHEMERAL) {
                recentCache.delete(id);
                return;
            }
            if (Array.isArray(data.attachments)) prev.attachments = extractCachedFromRaw(data).attachments;
            if (Array.isArray(data.embeds)) prev.hasEmbeds = data.embeds.length > 0;
            if (typeof data.content !== "string" || data.content === previous) return;
            prev.content = data.content;
            prev.mentionsMe = doesMentionMe({ ...data, author: { id: prev.authorId } });
            if (shouldIgnore(prev, prev.mentionsMe)) return;

            appendLog({
                id,
                channelId: prev.channelId,
                guildId: prev.guildId,
                authorId: prev.authorId,
                author: prev.author,
                content: `${previous} -> ${prev.content}`,
                editOffset: previous.length,
                kind: "edited",
                ...(prev.hasEmbeds ? { hasEmbeds: true } : {}),
                at: Date.now(),
            });
        },
        MESSAGE_DELETE(data: Record<string, any>) {
            const id = data?.id ? String(data.id) : "";
            const channelId = typeof data?.channel_id === "string" ? data.channel_id : undefined;
            if (id) captureDelete(id, channelId);
            flushLogs();
        },
        MESSAGE_DELETE_BULK(data: { ids?: string[]; channel_id?: string }) {
            if (!Array.isArray(data?.ids) || data.ids.length > 100) return;
            for (const id of data.ids) {
                if (typeof id === "string") captureDelete(id, data.channel_id);
            }
            flushLogs();
        },
    },
});
