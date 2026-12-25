# IR remote

**Not on the player yet.** The IR remote runs only in the desktop
simulator, and its codes have not been tried on a real device.

The player sends the codes of infrared remotes through an **IR adapter in
the headphone jack** (two infrared LEDs, one each way round between left
and right). Take headphones off first: they get a loud, very high tone.

In the simulator: `--script "set:irdemo=1 goto:Ir"`.

![Remotes](../shots/ir_list_dark.png) ![A remote](../shots/ir_grid_dark.png)

## Remotes

The list has your **Favourites**, **Find a code**, the files in the card's
`/IR` folder and the built-in remotes: televisions (Samsung, LG, Sony,
Panasonic, RC5), an amplifier and a CD player (RC5), a projector (InFocus).

| Key | Does |
|---|---|
| **OK** | Send the button; hold it to repeat |
| **Up / Down / Prev / Next** | Move |
| **Menu** | Add to favourites (or remove), View, Vol keys |
| **Back** | Stop a macro; back to the list |

The line at the bottom shows the last code sent. **View** is a list, a grid
or what the file asks for. **Vol keys** can press the remote's volume
buttons.

## Find a code

For a device whose remote you do not have. Point the adapter at it, choose
a protocol with **Prev / Next** ("Known codes" first) and press **OK**: a
power code goes out every second. Press OK when the device reacts, then
**Up** to go back one code at a time. **Menu** keeps the code as a
favourite and sets the time for each (Per code).

## Your own files

Put text files into `/IR` (up to 16 KB, 96 buttons):

```text
name: Living room
layout: grid 2
volume: Louder, Quieter
TV = nec 4 8
Louder = rc5 16 16
Quieter = rc5 16 17
macro Film = TV, 2 s, Louder, 500 ms, Louder
```

* `button = protocol device function`. Protocols: `nec`, `nec2`,
  `samsung`, `sony12`, `sony15`, `sony20`, `rc5`, `rc6`, `panasonic`,
  `kaseikyo`, `jvc`, `sharp`. A second device number follows a dot
  (`nec 4.251 8`); `0x` numbers are hexadecimal.
* `macro name = button, pause, button`.
* `button = pronto 0000 …` for a Pronto hex code.
* `button = raw 38000: 9000 4500 560 …` for anything else: the carrier in
  Hz, then light and pause in microseconds. This is how to add an **air
  conditioner**, whose codes hold the whole state: one button for each
  state you use, captured with an infrared receiver. After a `|` comes the
  part repeated while OK is held; `\` at the end goes on in the next line.

These work too: LIRC `.conf` files (the usual "space encoded" and raw
ones), files of Pronto hex codes (`.hex`), and `.csv` files with name,
protocol, device, subdevice and function. The player says how many buttons
it could not use.

Remotes with a carrier above 43 kHz (some use 56 kHz) cannot be sent.
