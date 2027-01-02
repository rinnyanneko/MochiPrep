# Use MochiPrep from Telegram

MochiPrep's Telegram plugin runs a bot of your own. Telegram does not make it, and MochiPrep is not affiliated with Telegram. It posts your notifications to a private chat, a group or a channel, and takes commands from the people you list: see accounts, positions, agents, trades and charts, pause or stop agents, and, after a confirmation, start agents, close positions and execute suggestions. Arming an account, limits and keys stay in the app.

The bot runs on your computer. It works only while MochiPrep is running and online there. Nobody else runs a server for it, and MochiPrep's authors cannot see it.

The plugin has only been run against a simulated Telegram, never Telegram itself, channels included.

You need a Telegram account.

## 1. Create the bot

1. In Telegram, open a chat with [@BotFather](https://t.me/BotFather) and send `/newbot`.
2. Give it a name, then a username that ends in `bot`.
3. BotFather answers with the bot's token, which looks like `123456789:AA...`. Copy it.

Anyone who has this token controls the bot. Do not paste it into a chat or a screenshot. For a bot you already have, send `/token` to BotFather to see its token.

## 2. Install the plugin

1. In MochiPrep, open **Settings > Integrations** and press **Install** beside Telegram.
2. Read what it asks for and approve it. A plugin runs as you, with no sandbox.
3. Press **Settings** beside it, paste the token under **Bot token**, and press **Save**.

The token is stored like an AI key: unencrypted unless you set a master password, and never shown again.

## 3. Add yourself

Telegram does not show anyone's id, so the bot tells you yours.

1. In Telegram, open a chat with your bot (search for its username) and press **Start**, or send it any message.
2. In MochiPrep, the plugin's status now names you with your id, for 10 minutes: "Not on the list, wrote to the bot: Ann (123456789)".
3. Add that id under **People** and press **Save access**.

The bot can write only to people who started a chat with it. Until you do, its status says so.

## 4. Add a group

1. Add the bot to the group like any member.
2. Send any command there, such as `/status@YourBot`. The bot does not answer in the group: it tells you the group's id in your private chat. A group's id starts with `-`.
3. Add that id under **Chats** and press **Save access**.

When a group becomes a supergroup, Telegram gives it a new id. The plugin's status names the new one; put it in place of the old.

## 5. Add a channel

A channel only receives notifications: nobody sends the bot commands there, and its posts have no buttons, since anyone who follows the channel could press them.

1. In the channel's settings, add the bot as an admin and let it post messages.
2. The bot tells you the channel's id in your private chat, if you are on the list. A channel's id starts with `-100`. For a public channel you can instead use its name, such as `@yourchannel`.
3. Add that id or name under **Chats** and press **Save access**.

If the bot is not an admin who may post, the plugin's status says so.

## 6. Choose the notifications

In **Settings > Notifications**, the bot's private chats, groups and channels now appear beside the other places. **On** arrives silently in a private chat and in a channel, and without a mention in a group. **Ping** makes a sound in a private chat and in a channel, and in a group mentions the people whose **Ping** box is ticked. Press **Send test** to check.

## Commands

Type `/` in a private chat with the bot or in a listed group. In a group, Telegram may add the bot's name, as in `/status@YourBot`.

| command | what it does |
| --- | --- |
| `/help` | Lists the commands. **Start** does the same. |
| `/status`, `/positions`, `/agents`, `/agent`, `/signals`, `/trades` | Show your accounts, positions, agents, waiting suggestions and the latest fills. |
| `/chart` | A candle chart as a picture, with buttons for other timeframes. |
| `/pause`, `/stop_all`, `/disarm`, `/dismiss` | Run at once, since they only lower risk. |
| `/start`, `/resume`, `/close`, `/execute` | Ask first. Nothing happens until you press **Confirm**, within 60 seconds. |
| `/mode`, `/tell` | Switch an agent between signal and auto, or write to it. They ask first when that could lead to real orders. |

A command that needs an agent, a suggestion or a pair and comes without one gets a button for each choice. You can give 20 commands a minute. A command that reaches MochiPrep too late is not run, and the answer says so.

## Who sees what

- Everyone in a group sees the answers given there, whether or not they are on your list. Telegram has no message that only one person in a group sees, so use the private chat for anything private. Notifications to a group are visible to everyone in it.
- Someone who is not on your list gets no answer at all, in a private chat or a group, unless they use a command you opened in a listed group.
- Under **Who else can use what**, you choose which commands that only read anyone in your listed groups may use, with the buttons on their answers. The market chart is open unless you turn it off. Commands that trade or talk to agents always need the list. People not on the list may give 5 commands a minute each, and 30 a minute together.
- The command menu appears only in your listed people's private chats and in listed groups. In a group, everyone sees the commands you opened to them, and the people on your list see all of them.

Telegram's **privacy mode** is on for a new bot: in a group, the bot receives only commands, not the rest of the talk. Leave it on. MochiPrep needs nothing else.

## If something goes wrong

- **"Telegram does not accept this bot token"**: the token is wrong or was revoked. Send `/token` to BotFather and save the one it gives.
- **"... has not started a chat with the bot, or blocked it"**: that person must open a chat with the bot and press **Start**.
- **"The bot is not in the group or channel ..."**: the id is wrong, or the bot was removed. Add it again.
- **"The bot cannot post in the channel ..."**: make the bot an admin of the channel who may post messages.
- **"Another program reads this bot's messages"**: a second copy of MochiPrep, or another program, uses the same token, or a webhook was set for it elsewhere. Notifications still go out, but commands may go to the other program. Stop the other one. A webhook stays until it is removed, even when the program that set it is gone: remove it with the program or service that set it, or create a new bot for MochiPrep. MochiPrep never removes a webhook, since it may be yours.
- **It says its key is not accepted**: you changed between a Dev and a Stable version of MochiPrep, which sign the plugin with different keys. Press **Update to ...** beside Telegram in **Settings > Integrations** and approve it. The token and the lists stay.
- **The token leaked**: send `/revoke` to BotFather and choose the bot. The old token stops working at once. Then save the new one in MochiPrep.

To stop using the bot, press **Remove plugin** on its page, which deletes the saved token, and send `/deletebot` to BotFather if you no longer want the bot.
