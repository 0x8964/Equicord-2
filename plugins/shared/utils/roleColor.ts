import { GuildMemberStore, GuildStore } from "@api/Stores";

export function roleColors(guildId: string) {
    const guild = GuildStore.getGuild(guildId);
    const roles = new Map<string, { position: number; color: string }>();
    for (const role of Array.isArray(guild?.roles) ? guild.roles : []) {
        const color = Number(role?.color);
        if (!Number.isInteger(color) || color < 1 || color > 0xffffff) continue;
        roles.set(role.id, { position: Number(role.position) || 0, color: "#" + color.toString(16).padStart(6, "0") });
    }
    return (userId: string, roleIds?: string[]) => {
        let highest: { position: number; color: string } | undefined;
        for (const id of roleIds ?? GuildMemberStore.getMember(guildId, userId)?.roles ?? []) {
            const role = roles.get(id);
            if (role && (!highest || role.position > highest.position)) highest = role;
        }
        return highest?.color;
    };
}
