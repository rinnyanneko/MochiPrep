# Use MochiPrep from Discord

MochiPrep's Discord plugin runs a bot of your own. Discord does not make it, and MochiPrep is not affiliated with Discord. It posts your notifications to a private chat or a channel, and takes commands from the people you list: see accounts, positions, agents and charts, pause or stop agents, and, after a confirmation, start agents, close positions and execute suggestions. Arming an account, limits and keys stay in the app.

The bot runs on your computer. It works only while MochiPrep is running and online there. Nobody else runs a server for it, and MochiPrep's authors cannot see it.

The plugin has only been run against a simulated Discord, never Discord itself.

You need a Discord account, and a server you manage. A server only you are in is enough: in Discord, press **+** > **Create My Own**.

## 1. Create the bot

1. Open the [Discord Developer Portal](https://discord.com/developers/applications) and press **New Application**. The name you give it is the bot's name.
2. Open **Bot** and press **Reset Token**. Copy the token. Discord shows it once.

Anyone who has this token controls the bot. Do not paste it into a chat or a screenshot. The bot needs none of the **Privileged Gateway Intents**, so leave them off. If only you should be able to add it to servers, turn off **Public Bot** (Discord may ask you to set **Installation** > **Install Link** to **None** first).

## 2. Install the plugin

1. In MochiPrep, open **Settings > Integrations** and press **Install** beside Discord.
2. Read what it asks for and approve it. A plugin runs as you, with no sandbox.
3. Press **Settings** beside it, paste the token under **Bot token**, and press **Save**.

The token is stored like an AI key: unencrypted unless you set a master password, and never shown again.

## 3. Add the bot to your server

While the bot is in no server, its page shows a link. Open it, choose your server and press **Authorize**. It asks to view channels, send messages, embed links and attach files, and nothing else. The page notices within a minute.

## 4. Say who and where

MochiPrep answers the people you list, and in a server only in the channels you list. Anyone else in a listed channel can use only the market chart, unless you change that (see [Who sees what](#who-sees-what)).

1. In Discord, open **User Settings > Advanced** and turn on **Developer Mode**.
2. Right-click your own name and choose **Copy User ID**. Add it under **People**.
3. To use a channel, right-click the channel, choose **Copy Channel ID**, and add it under **Chats**. A private channel must also let the bot in.
4. Press **Save access**.

You do not have to add a private chat with the bot: everyone under **People** can use one. The bot can only write to someone who shares a server with it and accepts direct messages from that server.

## 5. Choose the notifications

In **Settings > Notifications**, the bot's private chats and channels now appear beside the other places. **On** arrives silently in a private chat and without a mention in a channel. **Ping** makes a sound in a private chat, and in a channel mentions the people whose **Ping** box is ticked. Press **Send test** to check.

## Commands

Type `/` in a private chat with the bot or in a listed channel.

| command | what it does |
| --- | --- |
| `/help` | Lists the commands. |
| `/status`, `/positions`, `/agents`, `/agent`, `/signals`, `/trades` | Show your accounts, positions, agents, waiting suggestions and the latest fills. |
| `/chart` | A candle chart as a picture, with buttons for other timeframes. The plugin's settings choose the timeframe when you do not. |
| `/pause`, `/stop_all`, `/disarm`, `/dismiss` | Run at once, since they only lower risk. |
| `/start`, `/resume`, `/close`, `/execute` | Ask first. Nothing happens until you press **Confirm**, within 60 seconds. |
| `/mode`, `/tell` | Switch an agent between signal and auto, or write to it. They ask first when that could lead to real orders. |

While you fill in a symbol, an account, an agent or a suggestion, Discord lists what fits: your open positions' pairs first, then your agents' pairs and the rest. A command that needs an agent or a suggestion and comes without one gets a button for each. You can give 20 commands a minute. A command that reaches MochiPrep too late is not run, and the answer says so. If Discord says that the application did not respond, the command did not reach MochiPrep and did not run.

## Who sees what

- Everyone in a channel sees the answers given there, whether or not they are on your list. Turn on **Answer only to me in channels** in the plugin's settings, or use the private chat. Notifications to a channel are always visible to everyone in it.
- Someone who is not on your list is told "Not available", and only they see that, unless they use a command you opened in a listed channel.
- Under **Who else can use what**, you choose which commands that only read anyone in your listed channels may use, with the buttons on their answers. The market chart is open unless you turn it off, also for a list you saved before this choice existed. Commands that trade or talk to agents always need the list. People not on the list may give 5 commands a minute each, and 30 a minute together, and Discord shows them only the commands you opened.
- In a server, Discord shows the commands only to its administrators. To let someone else use them, open **Server Settings > Integrations**, choose the bot and add them there. Except for the commands you opened, they must also be on your list in MochiPrep: MochiPrep checks that itself, every time.

## If something goes wrong

- **"Discord does not accept this bot token"**: the token is wrong or was reset. Copy a new one from the Developer Portal and save it again.
- **"The bot cannot see the channel ..."**: the id is wrong, or the channel is private and the bot was not let in.
- **No commands appear**: restart Discord, and check that you are an administrator of the server or were allowed to use them.
- **It says its key is not accepted**: you changed between a Dev and a Stable version of MochiPrep, which sign the plugin with different keys. Press **Update to ...** beside Discord in **Settings > Integrations** and approve it. The token and the lists stay.
- **The token leaked**: press **Reset Token** in the Developer Portal. The old one stops working at once. Then save the new one in MochiPrep.

To stop using the bot, press **Remove plugin** on its page, which deletes the saved token, and delete the application in the Developer Portal.
