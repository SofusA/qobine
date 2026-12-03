# Disconnect

This release brings a self-hostable Connect feature called "Disconnect".

You can host the server yourself, or you can use my public at:
<https://qobine-disconnect.iot-lab.dk> Please don't abuse it 😄

## How to use

When running the web or rfid project provide the following flags:

```sh
--disconnect-device-name <DISCONNECT_DEVICE_NAME> \
--disconnect-password <DISCONNECT_PASSWORD>       \
--disconnect-server-url <DISCONNECT_SERVER_URL>
```

eg: `web-module --disconnect-device-name livingroom --disconnect-password
very-secret --disconnect-server-url https://qobine-disconnect.iot-lab.dk`

The password can also be set with the `QOBINE_DISCONNECT_PASSWORD` environment
variable.

Instead of flags, Disconnect can be set up in the
[config file](/README.md#configuration):

```toml
[shared_playback]
mode = "disconnect"
device_name = "livingroom"
disconnect_server_url = "https://qobine-disconnect.iot-lab.dk"
```

The password is not stored in the config file. Set it in preferences or with
the flag or environment variable.

Now when you open the web ui, you will be able to see a music note icon, where
you can select all running clients (web or rfid) with the same password.

## Why not Qobuz connect?

Good question.

The official Qobuz Connect protocol is undocumented, and generally not fun to
develop against.

The needed code for "Disconnect" is also required for Qobuz
Connect to control, activate and deactivate a player (client).

Qobuz Connect would also allow us to use the official smartphone app for controlling.
I personally don't use the official app, so this is not compelling for me.
