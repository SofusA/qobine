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

The password can also be given with the `QOBINE_DISCONNECT_PASSWORD`
environment variable, which keeps it out of the process list.

Instead of the flags, the device name and server url can be set in the
`[shared_playback]` section of the [config file](/README.md#configuration):

```toml
[shared_playback]
mode = "disconnect"
device_name = "livingroom"
disconnect_server_url = "https://qobine-disconnect.iot-lab.dk"
```

The password is not stored in the file. Set it in the preferences, or pass it
with `--disconnect-password` or `QOBINE_DISCONNECT_PASSWORD`; a password given
this way replaces the stored one. If the password or url is missing, shared
playback stays off and a warning is logged.

When all three flags are given, they are used for that run instead of the
config file.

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
