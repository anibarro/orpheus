//! The built-in remotes, in this project's own file format.
//!
//! The layouts are this project's; the numbers are the few everyday
//! functions of each family, from: Philips' RC-5 command tables
//! (Wikipedia, "RC-5"); San Bergmans' list of Sony's (sbprojects.net);
//! LG's key-code table in its television owner's manuals; InFocus' "Remote
//! IR Information" for the IN5312a; and, for Samsung and Panasonic
//! televisions, the captures published in Tasmota's documentation. None has
//! been tried on a real device yet.
//!
//! There is no air conditioner: its codes hold the whole state and differ
//! by model, so they come from the owner's file (the user manual has an
//! example with raw codes).

/// A built-in remote.
#[derive(Clone, Copy, Debug)]
pub struct Layout {
    pub name: &'static str,
    pub text: &'static str,
}

/// The built-in remotes.
pub const LAYOUTS: [Layout; 8] = [
    Layout {
        name: "TV · Samsung",
        text: "layout: grid 3
Power = samsung 7 2
Source = samsung 7 1
Mute = samsung 7 15
Vol+ = samsung 7 7
Up = samsung 7 96
Ch+ = samsung 7 18
Left = samsung 7 101
OK = samsung 7 104
Right = samsung 7 98
Vol- = samsung 7 11
Down = samsung 7 97
Ch- = samsung 7 16
Menu = samsung 7 26
Back = samsung 7 88
Info = samsung 7 31
1 = samsung 7 4
2 = samsung 7 5
3 = samsung 7 6
4 = samsung 7 8
5 = samsung 7 9
6 = samsung 7 10
7 = samsung 7 12
8 = samsung 7 13
9 = samsung 7 14
0 = samsung 7 17
",
    },
    Layout {
        name: "TV · LG",
        text: "layout: grid 2
Power = nec 4 8
Mute = nec 4 9
Vol+ = nec 4 2
Ch+ = nec 4 0
Vol- = nec 4 3
Ch- = nec 4 1
Input = nec 4 11
",
    },
    Layout {
        name: "TV · Sony",
        text: "layout: grid 2
Power = sony12 1 21
Mute = sony12 1 20
Vol+ = sony12 1 18
Ch+ = sony12 1 16
Vol- = sony12 1 19
Ch- = sony12 1 17
",
    },
    Layout {
        name: "TV · Panasonic",
        text: "layout: grid 3
Power = panasonic 128 61
Input = panasonic 128 5
Mute = panasonic 128 50
Vol+ = panasonic 128 32
Up = panasonic 128 74
Ch+ = panasonic 128 52
Left = panasonic 128 78
OK = panasonic 128 73
Right = panasonic 128 79
Vol- = panasonic 128 33
Down = panasonic 128 75
Ch- = panasonic 128 53
Menu = panasonic 128 82
Back = panasonic 128 212
Info = panasonic 128 57
",
    },
    Layout {
        name: "TV · RC5",
        text: "layout: grid 3
Power = rc5 0 12
Ext 1 = rc5 0 56
Mute = rc5 0 13
Vol+ = rc5 0 16
Ch+ = rc5 0 32
Vol- = rc5 0 17
Ch- = rc5 0 33
1 = rc5 0 1
2 = rc5 0 2
3 = rc5 0 3
4 = rc5 0 4
5 = rc5 0 5
6 = rc5 0 6
7 = rc5 0 7
8 = rc5 0 8
9 = rc5 0 9
0 = rc5 0 0
",
    },
    Layout {
        name: "Amplifier · RC5",
        text: "layout: grid 2
Power = rc5 16 12
Mute = rc5 16 13
Vol+ = rc5 16 16
Vol- = rc5 16 17
Bass+ = rc5 16 22
Bass- = rc5 16 23
Treble+ = rc5 16 24
Treble- = rc5 16 25
",
    },
    Layout {
        name: "CD player · RC5",
        text: "layout: grid 3
Play = rc5 20 53
Pause = rc5 20 48
Stop = rc5 20 54
Next = rc5 20 32
Prev = rc5 20 33
Power = rc5 20 12
",
    },
    Layout {
        name: "Projector · InFocus",
        text: "layout: grid 3
On = nec 0x4E87 0x3A
Off = nec 0x4E87 0x39
Source = nec 0x4E87 0x10
Vol+ = nec 0x4E87 0x08
Up = nec 0x4E87 0x13
Mute = nec 0x4E87 0x59
Left = nec 0x4E87 0x11
Select = nec 0x4E87 0x32
Right = nec 0x4E87 0x12
Vol- = nec 0x4E87 0x04
Down = nec 0x4E87 0x14
Blank = nec 0x4E87 0x31
Menu = nec 0x4E87 0x02
Freeze = nec 0x4E87 0x0E
Info = nec 0x4E87 0x5E
",
    },
];
