# Authenticator

Authenticator shows one-time sign-in codes (time-based TOTP and
counter-based HOTP) from an encrypted vault behind a PIN, and types them
into a computer over USB.

**The PIN stops casual use, not someone with the player and a cable**,
who can copy the flash and try every PIN. See
[SECURITY.md](../../SECURITY.md).

## The PIN

The first time, a note says so; then choose a PIN of 4–8 digits and
enter it again.

![PIN pad](../shots/auth_locked_dark_latin.png)

| Key | Does |
|---|---|
| **Up / Down / Prev / Next** | Move over the pad |
| **OK** | Press the key (◂ deletes, ✓ finishes) |
| **Hold OK** | Finish |
| **Back** | Delete a digit; with none, leave |

After a wrong PIN the pad waits: 1 s, doubling each time, up to 5
minutes. The vault locks when you leave with Back, when the screen goes
off and after 60 s without a key.

## Adding accounts

Put one `otpauth://` line per account (most sites show it under "can't
scan the code?") into `/.orpheus/otp-import.txt` on the card, then
**Menu › Import from card**:

```
otpauth://totp/Example:alice@example.org?secret=JBSWY3DPEHPK3PXP&issuer=Example
```

Blank lines and lines starting with `#` are skipped; HOTP lines need
`counter=`. If every line was added or already there, the file is
overwritten with zeros and deleted ("File deleted"; the card may keep old
copies). Otherwise it stays ("File kept") with a count of lines not
understood. The vault holds 32 accounts. The developer tools can also
send an account over USB; the player asks "Add this account?".

## Codes

![Accounts](../shots/auth_list_dark_latin.png)

Each row shows the account and its code; a bar under the code shrinks
with the seconds left, red in the last 5.

| Key | List | Big code |
|---|---|---|
| **OK** | Show the big code | Type it |
| **Up / Down** | Choose an account | Previous / next account |
| **Back** | Lock and leave | Back to the list |

An HOTP account shows dashes until **Menu › Next code**. Time-based codes
need the clock: while it is not set the list says "Clock not set" and
shows dashes. Set the time and time zone in [Settings](settings.md) ›
Date and time, or from a computer.

![A code](../shots/auth_code_dark_latin.png)

## Typing a code

Connect the player, focus a text field on the computer, and press OK on
the big code: the player becomes a USB keyboard and types the digits.
It cannot type while the computer has the card as a drive. Settings ›
USB: **Keyboard layout** (the computer's: US, UK, German, French),
**Digits from keypad**, **Enter after code** (on).

## Menu

Import from card, Move up / down, Delete…, Time check (the time in UTC that
the codes use), Change PIN (asks for the present PIN first; a wrong one
locks the vault), Lock, Wipe vault… (every account is gone for good). If
the app says "Vault damaged", wipe it and import again.

## What has been tested

The PIN screen and typing over USB work on the player. Signing in to a real
site has **not been checked yet** (user check 24 in
[USER-CHECKS.md](../USER-CHECKS.md)).

## Not in the player's firmware yet

These work in the simulator (`--script "set:otpentry=on"`).

**Menu › Add by hand…** asks for site, name, secret key and settings, then
shows the code: compare it before OK saves. **Menu › Rename…** changes site
and name.

![Keyboard](../shots/auth_type_site_dark_latin.png)

| Key | Does |
|---|---|
| **Up / Down / Prev / Next** | Move over the keys |
| **OK**, **hold OK** | Type; finish |
| **Back** | Delete; on an empty field, leave |
| **Menu** | Letters, numbers, symbols |

A **passphrase** (12 characters or more; best four random words) also
protects a copied flash. Forgotten, the accounts are lost.
