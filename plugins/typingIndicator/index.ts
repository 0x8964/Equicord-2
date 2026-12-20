import { definePluginSettings, Settings } from "@api/Settings";
import { Devs } from "@utils/constants";
import { typingIndicator } from "@utils/typingIndicator";
import definePlugin, { OptionType } from "@utils/types";

const IndicatorMode = {
    Dots: 1,
    Avatars: 2,
} as const;

const settings = definePluginSettings({
    includeCurrentChannel: {
        type: OptionType.BOOLEAN,
        description: "Whether to show the typing indicator for the currently selected channel",
        default: true,
    },
    includeMutedChannels: {
        type: OptionType.BOOLEAN,
        description: "Whether to show the typing indicator for muted channels.",
        default: false,
    },
    includeIgnoredUsers: {
        type: OptionType.BOOLEAN,
        description: "Whether to show the typing indicator for ignored users.",
        default: false,
    },
    includeBlockedUsers: {
        type: OptionType.BOOLEAN,
        description: "Whether to show the typing indicator for blocked users.",
        default: false,
    },
    indicatorMode: {
        type: OptionType.SELECT,
        description: "How should the indicator be displayed?",
        options: [
            { label: "Avatars and animated dots", value: IndicatorMode.Dots | IndicatorMode.Avatars, default: true },
            { label: "Animated dots", value: IndicatorMode.Dots },
            { label: "Avatars", value: IndicatorMode.Avatars },
        ],
    },
});

definePlugin({
    name: "TypingIndicator",
    description: "Adds an indicator if someone is typing on a channel.",
    tags: ["Notifications", "Appearance", "Servers"],
    authors: [Devs.Nuckyz, Devs.fawn, Devs.Sqaaakoi],
    isVencord: true,
    isModified: true,
    settings,
    ...typingIndicator(() => ({
        currentOnly: false,
        current: settings.store.includeCurrentChannel && !Settings.plugins.TypingTweaks?.enabled,
        muted: settings.store.includeMutedChannels,
        ignored: settings.store.includeIgnoredUsers,
        blocked: settings.store.includeBlockedUsers,
        avatars: Boolean(settings.store.indicatorMode & IndicatorMode.Avatars),
        dots: Boolean(settings.store.indicatorMode & IndicatorMode.Dots),
    })),
});
