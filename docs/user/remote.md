# Remote

The player as a presentation remote: next and previous slide, black screen,
a timer or countdown and a slide counter in your hand.

**Not in the released firmware yet**, and not tried on a player; it works in
the simulator. It needs a **USB cable**: how to send keys over the player's
Bluetooth is not known yet.

![Remote](../shots/remote_countdown_dark_latin.png)

## Using it

1. Open Home › Bluetooth › **Remote** and choose your **App**.
2. Connect the cable and press OK on **USB**. Before that the player
   sends nothing.
3. Click into your presentation on the computer, and press OK to start.

| Key | Does |
|---|---|
| Next / Prev | next / previous slide |
| OK | start the show (after an end: go on from the current slide) |
| hold OK | end the show |
| Down | black screen, and back |
| Up | white screen, and back |
| Volume keys | the computer's volume |
| Menu | timer, app, black and white screen, Disconnect |
| Back | leave (asks while a show runs; it goes on on the computer) |

**The keys go to whatever window is in front on the computer.**

The first line shows the connection: green while the computer takes keys,
else what is wrong. The slide counter counts your presses. If the show was
started on the computer, switch **Show running** on in the menu.

## Timer

**Counts up** or **Countdown** (its **Length**, and when to **Warn**). The countdown turns amber ("Nearly over"),
then red ("Over time"), and the backlight flashes each time. **Reset timer**
also sets the slide counter to 1.

During a show the screen stays on. With **Screen › Goes dark** it
goes off as usual and the keys keep working. Power locks the keys; then
nothing is sent.

## Apps, Windows and Mac

| App | Start | Go on from this slide |
|---|---|---|
| PowerPoint (Windows) | F5 | Shift+F5 |
| Mac PowerPoint | Cmd+Shift+Enter | Cmd+Enter |
| Keynote (Mac) | Cmd+Option+P, from the selected slide | the same |
| Google Slides (Windows, Linux, ChromeOS) | Ctrl+F5, from the current slide | the same |
| Mac Slides | Cmd+Shift+Enter | Cmd+Enter |
| Impress (all systems) | F5 | Shift+F5 |
| PDF, browser | F11 (full screen) | F11 |
| Generic | nothing: start it at the computer | nothing |

* All of them take Right, Left and Esc, and B and W for black and white;
  **PDF, browser** scrolls with Up and Down instead and ends with F11.
* On a Mac F11 is not full screen in a browser: start it at the computer
  (Fn+F in Chrome), or use **Custom** with Cmd+Ctrl+F.
* Adobe Acrobat's full screen is Ctrl+L: use **Custom**.
* **Media** is play/pause, next, previous, mute and volume.
* B and W are typed for the layout in Settings › USB › **Keyboard layout**.
  Set it to the computer's.

**Custom**: choose it, then **Keys**, and pick what each key of the player
presses.

The keys are those the makers document:
[Microsoft](https://support.microsoft.com/en-us/office/use-keyboard-shortcuts-to-deliver-powerpoint-presentations-1524ffce-bd2a-45f4-9a7f-f18b992b93a0),
[Apple](https://support.apple.com/guide/keynote/keyboard-shortcuts-tanfde4a3e6d/mac),
[Google Slides](https://support.google.com/docs/answer/1696717?hl=en),
[LibreOffice](https://help.libreoffice.org/latest/en-US/text/simpress/04/01020000.html),
[Chrome](https://support.google.com/chrome/answer/157179?hl=en).

## With the rest of the player

Music keeps playing. Connecting ends the USB sound card; it is refused while
the computer uses the memory card or a disk image. If something else takes
the cable, the remote says so, and OK connects it again. The connection
stays when you leave the app, until **Disconnect** or the cable is pulled.
Every key press releases itself.
