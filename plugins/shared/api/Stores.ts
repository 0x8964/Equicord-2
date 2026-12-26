import { PermissionsBits } from "@utils/constants";

const { stores } = equicord;

export const UserStore = Object.freeze({ getCurrentUser: stores.me, getUser: stores.user });
export const GuildStore = Object.freeze({ getGuild: stores.guild, getGuilds: stores.guilds });
export const GuildMemberStore = Object.freeze({ getMember: stores.member });
export const ChannelStore = Object.freeze({
    getChannel: stores.channel,
    getChannels: stores.channels,
    getPrivateChannels: stores.privateChannels,
    getDMChannelFromUserId: stores.dmChannel,
});
export const SelectedChannelStore = Object.freeze({ getChannelId: stores.activeChannelId });
export const WindowStore = Object.freeze({ isFocused: stores.windowFocused });
export const RelationshipStore = Object.freeze({ getRelationship: stores.relationship, getFriends: stores.friends, getBlocked: stores.blocked });
export const VoiceStateStore = Object.freeze({ getVoiceStateForUser: stores.voiceState, getVoiceStatesForChannel: stores.voiceChannelUsers, getAllVoiceStates: stores.voiceStates });
export const PresenceStore = Object.freeze({ getPresence: stores.presence, getStatus: stores.status });
export const MessageStore = Object.freeze({ getMessage: stores.message, getMessages: stores.messages });
export const { DraftType } = equicord.commands;
export const UploadAttachmentStore = Object.freeze({
    getUpload: equicord.commands.uploads.getUpload,
    getUploads: equicord.commands.uploads.getUploads,
    getFirstUpload: equicord.commands.uploads.getFirstUpload,
    getUploadCount: equicord.commands.uploads.getUploadCount,
});
export const UploadManager = Object.freeze({ clearAll: equicord.commands.uploads.clearAll });

const ALL_PERMISSIONS = (1n << 64n) - 1n;
const THREAD_TYPES = new Set([10, 11, 12]);

function toBits(value: unknown): bigint {
    try {
        return BigInt(String(value ?? 0));
    } catch {
        return 0n;
    }
}

interface GuildAccess {
    everything: boolean;
    perms: bigint;
    roleIds: Set<string>;
}

// One handler often checks every channel of a guild, so the guild is worked out once per run.
const guildAccess = new Map<string, GuildAccess | undefined>();

function computeGuildAccess(guildId: string, uid: string): GuildAccess | undefined {
    const guild = stores.guild(guildId);
    if (!guild) return undefined;
    if (String(guild.owner_id ?? "") === uid) return { everything: true, perms: ALL_PERMISSIONS, roleIds: new Set() };

    const member = stores.member(guildId, uid);
    const roles: any[] = Array.isArray(guild.roles) ? guild.roles : [];
    const everyone = roles.find(r => String(r?.id ?? "") === guildId);
    if (!everyone || !Array.isArray(member?.roles)) return undefined;
    const roleIds = new Set<string>(member.roles.map(String));

    let perms = toBits(everyone.permissions);
    for (const r of roles) {
        if (roleIds.has(String(r?.id ?? ""))) perms |= toBits(r.permissions);
    }
    return { everything: (perms & PermissionsBits.ADMINISTRATOR) !== 0n, perms, roleIds };
}

function getGuildAccess(guildId: string, uid: string): GuildAccess | undefined {
    const key = guildId + ":" + uid;
    if (guildAccess.has(key)) return guildAccess.get(key);
    if (!guildAccess.size) void Promise.resolve().then(() => guildAccess.clear());
    const access = computeGuildAccess(guildId, uid);
    guildAccess.set(key, access);
    return access;
}

function computePermissions(context: Record<string, any>, userId?: string): bigint | undefined {
    const isChannel = typeof context.type === "number";
    const guildId = isChannel ? context.guild_id : context.id;
    const uid = userId ?? stores.me()?.id;
    const access = typeof guildId === "string" && uid ? getGuildAccess(guildId, uid) : undefined;
    if (!access) return undefined;
    if (access.everything) return ALL_PERMISSIONS;
    const { roleIds } = access;
    let { perms } = access;
    if (!isChannel) return perms;

    const source = THREAD_TYPES.has(context.type) && context.parent_id
        ? stores.channel(context.parent_id) ?? context
        : context;
    const overwrites: any[] = Array.isArray(source.permission_overwrites) ? source.permission_overwrites : [];
    const everyoneOw = overwrites.find(ow => String(ow?.id ?? "") === guildId);
    if (everyoneOw) perms = (perms & ~toBits(everyoneOw.deny)) | toBits(everyoneOw.allow);

    let roleAllow = 0n;
    let roleDeny = 0n;
    for (const ow of overwrites) {
        const id = String(ow?.id ?? "");
        if (id === guildId || !roleIds.has(id) || (ow.type !== 0 && ow.type !== "role")) continue;
        roleAllow |= toBits(ow.allow);
        roleDeny |= toBits(ow.deny);
    }
    perms = (perms & ~roleDeny) | roleAllow;

    const memberOw = overwrites.find(ow => String(ow?.id ?? "") === uid && (ow.type === 1 || ow.type === "member"));
    if (memberOw) perms = (perms & ~toBits(memberOw.deny)) | toBits(memberOw.allow);
    return perms;
}

function can(permission: bigint, context: Record<string, any> | undefined, userId?: string): boolean {
    const perms = context && computePermissions(context, userId);
    return perms !== undefined && (perms & permission) === permission;
}

export const PermissionStore = Object.freeze({ can, computePermissions });
