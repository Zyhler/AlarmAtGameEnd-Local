# Alarm at Game End

A small Windows desktop app for alarms that can wait until your game is over.

Set an alarm, choose whether it should delay while a tracked game is active, and get a desktop notification plus an in-app popup when it fires. The app includes a default alarm sound and can use a custom sound file.

## Features

- Schedule and manage multiple pending alarms with short labels.
- Accept alarm times like `1:25`, `01:25`, `125`, and `0125`.
- Delay alarms while League of Legends or Counter-Strike 2 is in an active game.
- Use desktop notifications, a persistent in-app popup, and bundled or custom alarm sounds.
- Save settings, pending alarms, and recent logs between launches.
- Install optional WebAssembly extensions from a file, with enable, disable, and remove controls inside the same window.
- Share your live League of Legends picks and bans with your League Draft Saver (LDS) team using the [LDS Companion extension](#optional-lds-extension).

In-progress:
- Manage Discord pairing, owner-created invites, and allowed users from a dedicated Discord page. Polling starts automatically after pairing, temporary pairing codes are hidden once inactive, and new pending invites are surfaced on the Discord page.

## Game Detection 

League of Legends uses an LCU WebSocket subscription for gameflow changes. The app discovers the local client through its lockfile, with a manual path override available in the app. It fetches the current phase once on each connection, then receives updates without repeatedly polling the API. It reconnects automatically after the client restarts or the connection fails. The lockfile password is read only while the app is running and is not stored.

Counter-Strike 2 uses Game State Integration through a local listener. Install the GSI config from the app so CS2 can report active map state.

If game detection is unavailable when an alarm is due, the alarm fires instead of waiting indefinitely.

## Optional LDS extension

Only the player sharing champion select needs to install LDS Companion. Teammates can watch the feed on the LDS website alongside their draft plan.

1. Sign in to LDS and open your team's **Live Draft** page. Choose **Open live feed → Sharing settings → Get LDS Companion** to download `lds.alarm-extension`.
2. On the PC where you play League, open Alarm at Game End and choose **Extensions → Install extension from file**. Select the downloaded file, review its permissions, and click **Enable**.
3. Sign in to the League client. In LDS, choose **Share my champion select** under **Sharing settings**. Enter the website address and pairing code shown there into the extension, then click **Pair**.

To build the package from source or update an existing installation, see the [extension guide](docs/extensions.md).

## Plans

Add more games.
