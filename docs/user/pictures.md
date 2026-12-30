# Pictures

Pictures opens at the card's pictures folder and shows only folders and
pictures.

![Pictures](../shots/pictures_folder_dark_latin.png)

## Which folder it opens

The first of these folders on the card: `/Pictures`, `/Photos`, `/DCIM`
(a camera's folder). Upper or lower case does not matter (`/PICTURES` is
`/Pictures`). A card with none of them opens at its top level.

OK on a folder goes into it and Back comes out again; **Back from the
pictures folder goes to Home**. [Files](files.md) opens
pictures in the same viewer.

## Formats

JPEG (baseline and progressive), PNG, BMP, GIF (the first frame) and QOI.
Large pictures are scaled down while they load: a 1600 × 1200 JPEG takes a
moment and then fits the 128 × 128 screen with bars at the sides.
A damaged file shows "Cannot show this picture" instead of stopping.

![A picture](../shots/pictures_png_dark_latin.png)

## The folder as thumbnails

![Thumbnails](../shots/photos_grid_dark_latin.png)

A folder shows nine small pictures at a time, with the name of the marked
one below. **Prev / Next** go to the previous and next picture, **Up /
Down** a row up or down, **OK** opens it. You can move on before all of
them have appeared.

Thumbnails are made once and kept on the card in `/.orpheus/cache`, at
most about 10 MB. You can delete that folder; they are made again. While
a track is loaded no new ones are made, and pictures without one show a
placeholder. So does a picture that would take over a minute; open it once,
and its thumbnail is there from then on.

**Menu › Thumbnails** changes between this view and a plain list. The menu
also has Slideshow, Properties, Delete…, Sort by, Show hidden and Card
info.

## Keys in the viewer

| Key | Does |
|---|---|
| **OK** | Whole picture, then filling the screen, then full size |
| **Prev / Next** | Previous / next picture in the folder (other files are skipped) |
| **Up / Down** | Rotate by 90°; the picture stays that way |
| **Menu** | Slideshow, its interval, shuffle and repeat; rotate; fill the screen; set as wallpaper; details; delete |
| **Back** | Back to the folder |

At **full size** the four direction keys move over the picture; hold one to
go further. The small map in the corner shows where you are. Prev / Next at
the picture's edge go to the neighbouring picture.

![Full size](../shots/photos_full_size_dark_latin.png)

A progressive JPEG shows less detail at full size, and a large PNG takes
longer the further down you look.

## Wallpaper

**Menu › Set as wallpaper** puts what the screen shows behind Home and the
lock screen. It is dimmed so that text stays easy to read. The copy is kept
in `/.orpheus` on the card: you may delete the picture itself. Without the
card the background is plain. Turn it off in Settings › Display ›
Wallpaper. The high-contrast themes never show it.

## Deleting a picture

**Menu › Delete…** asks with the file's name first. A deleted picture
cannot be brought back.

## While music plays

Pictures and music share one block of memory. While a track is loaded
(playing or paused) the viewer and the slideshow show the pictures you have
**looked at before** without music, up to 512; the slideshow passes over the
others. To prepare a folder, let its slideshow run through once. For a
picture that is not ready, for **Fill** and for full size the viewer says
"Stop playback to view pictures" and shows it once playback stops.

## State

The thumbnails, full size, remembered rotation, wallpaper, delete, and the
slideshow's shuffle and repeat are new: they are in the player's firmware and
have **not been tried on the player yet** (user check 47 in
[USER-CHECKS.md](../USER-CHECKS.md)). Animated GIFs show their first frame.
