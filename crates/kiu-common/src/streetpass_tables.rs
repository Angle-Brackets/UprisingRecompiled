// Generated from retail USA build/extract/romfs/us/1.arc (json/02.json), 0.arc (03.bin), and code.bin (0x00CA8260).
// Do not hand-edit; regenerate with the same extraction script so Rust and TS stay bit-for-bit identical.

#[derive(Debug, Clone, Copy)]
pub struct CapParam {
    pub rank: i8,
    pub cost_bits: u32,
    pub limit_group: i8,
}

#[derive(Debug, Clone, Copy)]
pub struct SkillParam {
    pub rank: i8,
    pub cost_bits: u32,
    pub limit_group: i8,
    pub family: u8,
}

pub const STAR_PARAMS: [CapParam; 33] = [
    CapParam { rank: 0, cost_bits: 0x0000_0000, limit_group: -1 }, // 0
    CapParam { rank: 1, cost_bits: 0x40D9999A, limit_group: 12 }, // 1
    CapParam { rank: 2, cost_bits: 0x41294F21, limit_group: 12 }, // 2
    CapParam { rank: 3, cost_bits: 0x4165D174, limit_group: 12 }, // 3
    CapParam { rank: 4, cost_bits: 0x419129E4, limit_group: 12 }, // 4
    CapParam { rank: 5, cost_bits: 0x41AF6B0E, limit_group: 12 }, // 5
    CapParam { rank: 6, cost_bits: 0x41CDAC38, limit_group: 12 }, // 6
    CapParam { rank: 7, cost_bits: 0x41EBED62, limit_group: 12 }, // 7
    CapParam { rank: 8, cost_bits: 0x42051746, limit_group: 12 }, // 8
    CapParam { rank: 9, cost_bits: 0x421437DB, limit_group: 12 }, // 9
    CapParam { rank: 10, cost_bits: 0x42235870, limit_group: 12 }, // 10
    CapParam { rank: 11, cost_bits: 0x42327905, limit_group: 12 }, // 11
    CapParam { rank: 12, cost_bits: 0x4241999A, limit_group: 12 }, // 12
    CapParam { rank: -1, cost_bits: 0x4169999A, limit_group: 12 }, // 13
    CapParam { rank: -2, cost_bits: 0x41C11111, limit_group: 12 }, // 14
    CapParam { rank: -3, cost_bits: 0x4206AAAB, limit_group: 12 }, // 15
    CapParam { rank: -4, cost_bits: 0x422CCCCD, limit_group: 12 }, // 16
    CapParam { rank: 1, cost_bits: 0x40900000, limit_group: 13 }, // 17
    CapParam { rank: 2, cost_bits: 0x40E3C825, limit_group: 13 }, // 18
    CapParam { rank: 3, cost_bits: 0x411BC825, limit_group: 13 }, // 19
    CapParam { rank: 4, cost_bits: 0x4145AC38, limit_group: 13 }, // 20
    CapParam { rank: 5, cost_bits: 0x416F904A, limit_group: 13 }, // 21
    CapParam { rank: 6, cost_bits: 0x418CBA2F, limit_group: 13 }, // 22
    CapParam { rank: 7, cost_bits: 0x41A1AC38, limit_group: 13 }, // 23
    CapParam { rank: 8, cost_bits: 0x41B69E41, limit_group: 13 }, // 24
    CapParam { rank: 9, cost_bits: 0x41CB904A, limit_group: 13 }, // 25
    CapParam { rank: 10, cost_bits: 0x41E08254, limit_group: 13 }, // 26
    CapParam { rank: 11, cost_bits: 0x41F5745D, limit_group: 13 }, // 27
    CapParam { rank: 12, cost_bits: 0x42053333, limit_group: 13 }, // 28
    CapParam { rank: -1, cost_bits: 0x411B3333, limit_group: 13 }, // 29
    CapParam { rank: -2, cost_bits: 0x41844444, limit_group: 13 }, // 30
    CapParam { rank: -3, cost_bits: 0x41BAEEEF, limit_group: 13 }, // 31
    CapParam { rank: -4, cost_bits: 0x41F1999A, limit_group: 13 }, // 32
];

pub const SKILL_PARAMS: [SkillParam; 221] = [
    SkillParam { rank: 0, cost_bits: 0x0000_0000, limit_group: -1, family: 0 }, // 0
    SkillParam { rank: 1, cost_bits: 0x40866666, limit_group: 10, family: 1 }, // 1
    SkillParam { rank: 2, cost_bits: 0x40E66666, limit_group: 10, family: 1 }, // 2
    SkillParam { rank: 3, cost_bits: 0x41233333, limit_group: 10, family: 1 }, // 3
    SkillParam { rank: 4, cost_bits: 0x41533333, limit_group: 10, family: 1 }, // 4
    SkillParam { rank: -1, cost_bits: 0x40B9999A, limit_group: 10, family: 1 }, // 5
    SkillParam { rank: -2, cost_bits: 0x4139999A, limit_group: 10, family: 1 }, // 6
    SkillParam { rank: 1, cost_bits: 0x40C00000, limit_group: 11, family: 2 }, // 7
    SkillParam { rank: 2, cost_bits: 0x4129999A, limit_group: 11, family: 2 }, // 8
    SkillParam { rank: 3, cost_bits: 0x41733333, limit_group: 11, family: 2 }, // 9
    SkillParam { rank: 4, cost_bits: 0x419E6666, limit_group: 11, family: 2 }, // 10
    SkillParam { rank: -1, cost_bits: 0x4121999A, limit_group: 11, family: 2 }, // 11
    SkillParam { rank: -2, cost_bits: 0x41A0CCCD, limit_group: 11, family: 2 }, // 12
    SkillParam { rank: 1, cost_bits: 0x40A33333, limit_group: 11, family: 3 }, // 13
    SkillParam { rank: 2, cost_bits: 0x410AAAAB, limit_group: 11, family: 3 }, // 14
    SkillParam { rank: 3, cost_bits: 0x4143BBBC, limit_group: 11, family: 3 }, // 15
    SkillParam { rank: 4, cost_bits: 0x417CCCCD, limit_group: 11, family: 3 }, // 16
    SkillParam { rank: 1, cost_bits: 0x40900000, limit_group: 11, family: 4 }, // 17
    SkillParam { rank: 2, cost_bits: 0x40F33333, limit_group: 11, family: 4 }, // 18
    SkillParam { rank: 3, cost_bits: 0x412B3333, limit_group: 11, family: 4 }, // 19
    SkillParam { rank: 4, cost_bits: 0x415CCCCD, limit_group: 11, family: 4 }, // 20
    SkillParam { rank: 1, cost_bits: 0x4099999A, limit_group: 11, family: 5 }, // 21
    SkillParam { rank: 2, cost_bits: 0x41022222, limit_group: 11, family: 5 }, // 22
    SkillParam { rank: 3, cost_bits: 0x41377777, limit_group: 11, family: 5 }, // 23
    SkillParam { rank: 4, cost_bits: 0x416CCCCD, limit_group: 11, family: 5 }, // 24
    SkillParam { rank: 1, cost_bits: 0x40666666, limit_group: 8, family: 6 }, // 25
    SkillParam { rank: 2, cost_bits: 0x40BCCCCD, limit_group: 8, family: 6 }, // 26
    SkillParam { rank: 3, cost_bits: 0x41033333, limit_group: 8, family: 6 }, // 27
    SkillParam { rank: 4, cost_bits: 0x41280000, limit_group: 8, family: 6 }, // 28
    SkillParam { rank: -1, cost_bits: 0x40933333, limit_group: 8, family: 6 }, // 29
    SkillParam { rank: -2, cost_bits: 0x41133333, limit_group: 8, family: 6 }, // 30
    SkillParam { rank: 1, cost_bits: 0x4099999A, limit_group: 9, family: 7 }, // 31
    SkillParam { rank: 2, cost_bits: 0x40F9999A, limit_group: 9, family: 7 }, // 32
    SkillParam { rank: 3, cost_bits: 0x412CCCCD, limit_group: 9, family: 7 }, // 33
    SkillParam { rank: 4, cost_bits: 0x415CCCCD, limit_group: 9, family: 7 }, // 34
    SkillParam { rank: -1, cost_bits: 0x41066666, limit_group: 9, family: 7 }, // 35
    SkillParam { rank: -2, cost_bits: 0x41866666, limit_group: 9, family: 7 }, // 36
    SkillParam { rank: 1, cost_bits: 0x4079999A, limit_group: 9, family: 8 }, // 37
    SkillParam { rank: 2, cost_bits: 0x40CDDDDE, limit_group: 9, family: 8 }, // 38
    SkillParam { rank: 3, cost_bits: 0x410F7777, limit_group: 9, family: 8 }, // 39
    SkillParam { rank: 4, cost_bits: 0x41380000, limit_group: 9, family: 8 }, // 40
    SkillParam { rank: 1, cost_bits: 0x4079999A, limit_group: 9, family: 9 }, // 41
    SkillParam { rank: 2, cost_bits: 0x40CDDDDE, limit_group: 9, family: 9 }, // 42
    SkillParam { rank: 3, cost_bits: 0x410F7777, limit_group: 9, family: 9 }, // 43
    SkillParam { rank: 4, cost_bits: 0x41380000, limit_group: 9, family: 9 }, // 44
    SkillParam { rank: 1, cost_bits: 0x4079999A, limit_group: 9, family: 10 }, // 45
    SkillParam { rank: 2, cost_bits: 0x40CDDDDE, limit_group: 9, family: 10 }, // 46
    SkillParam { rank: 3, cost_bits: 0x410F7777, limit_group: 9, family: 10 }, // 47
    SkillParam { rank: 4, cost_bits: 0x41380000, limit_group: 9, family: 10 }, // 48
    SkillParam { rank: 1, cost_bits: 0x40866666, limit_group: -1, family: 11 }, // 49
    SkillParam { rank: 2, cost_bits: 0x40DEEEEF, limit_group: -1, family: 11 }, // 50
    SkillParam { rank: 3, cost_bits: 0x411BBBBC, limit_group: -1, family: 11 }, // 51
    SkillParam { rank: 4, cost_bits: 0x41480000, limit_group: -1, family: 11 }, // 52
    SkillParam { rank: -1, cost_bits: 0x40B9999A, limit_group: -1, family: 11 }, // 53
    SkillParam { rank: -2, cost_bits: 0x4139999A, limit_group: -1, family: 11 }, // 54
    SkillParam { rank: 1, cost_bits: 0x40666666, limit_group: -1, family: 12 }, // 55
    SkillParam { rank: 2, cost_bits: 0x40B77777, limit_group: -1, family: 12 }, // 56
    SkillParam { rank: 3, cost_bits: 0x40FBBBBC, limit_group: -1, family: 12 }, // 57
    SkillParam { rank: 4, cost_bits: 0x41200000, limit_group: -1, family: 12 }, // 58
    SkillParam { rank: -1, cost_bits: 0x40A00000, limit_group: -1, family: 12 }, // 59
    SkillParam { rank: -2, cost_bits: 0x41200000, limit_group: -1, family: 12 }, // 60
    SkillParam { rank: 1, cost_bits: 0x40D33333, limit_group: -1, family: 13 }, // 61
    SkillParam { rank: 2, cost_bits: 0x4149999A, limit_group: -1, family: 13 }, // 62
    SkillParam { rank: 3, cost_bits: 0x4194CCCD, limit_group: -1, family: 13 }, // 63
    SkillParam { rank: 4, cost_bits: 0x41C4CCCD, limit_group: -1, family: 13 }, // 64
    SkillParam { rank: 1, cost_bits: 0x412CCCCD, limit_group: -1, family: 14 }, // 65
    SkillParam { rank: 2, cost_bits: 0x41926666, limit_group: -1, family: 14 }, // 66
    SkillParam { rank: 3, cost_bits: 0x41CE6666, limit_group: -1, family: 14 }, // 67
    SkillParam { rank: 4, cost_bits: 0x42053333, limit_group: -1, family: 14 }, // 68
    SkillParam { rank: 1, cost_bits: 0x40833333, limit_group: 14, family: 15 }, // 69
    SkillParam { rank: 2, cost_bits: 0x4106147B, limit_group: 14, family: 15 }, // 70
    SkillParam { rank: 3, cost_bits: 0x414A8F5C, limit_group: 14, family: 15 }, // 71
    SkillParam { rank: 4, cost_bits: 0x4187851F, limit_group: 14, family: 15 }, // 72
    SkillParam { rank: 5, cost_bits: 0x41A9C28F, limit_group: 14, family: 15 }, // 73
    SkillParam { rank: 6, cost_bits: 0x41CC0000, limit_group: 14, family: 15 }, // 74
    SkillParam { rank: -1, cost_bits: 0x40ECCCCD, limit_group: 14, family: 15 }, // 75
    SkillParam { rank: -2, cost_bits: 0x4165DDDE, limit_group: 14, family: 15 }, // 76
    SkillParam { rank: -3, cost_bits: 0x41AAAAAB, limit_group: 14, family: 15 }, // 77
    SkillParam { rank: -4, cost_bits: 0x41E26666, limit_group: 14, family: 15 }, // 78
    SkillParam { rank: 1, cost_bits: 0x40ACCCCD, limit_group: 15, family: 16 }, // 79
    SkillParam { rank: 2, cost_bits: 0x41022222, limit_group: 15, family: 16 }, // 80
    SkillParam { rank: 3, cost_bits: 0x412DDDDE, limit_group: 15, family: 16 }, // 81
    SkillParam { rank: 4, cost_bits: 0x4159999A, limit_group: 15, family: 16 }, // 82
    SkillParam { rank: 1, cost_bits: 0x40866666, limit_group: 2, family: 17 }, // 83
    SkillParam { rank: 2, cost_bits: 0x40F9999A, limit_group: 2, family: 17 }, // 84
    SkillParam { rank: 3, cost_bits: 0x41366666, limit_group: 2, family: 17 }, // 85
    SkillParam { rank: 4, cost_bits: 0x41700000, limit_group: 2, family: 17 }, // 86
    SkillParam { rank: -1, cost_bits: 0x41200000, limit_group: 2, family: 17 }, // 87
    SkillParam { rank: -2, cost_bits: 0x41800000, limit_group: 2, family: 17 }, // 88
    SkillParam { rank: -3, cost_bits: 0x41B00000, limit_group: 2, family: 17 }, // 89
    SkillParam { rank: -4, cost_bits: 0x41E00000, limit_group: 2, family: 17 }, // 90
    SkillParam { rank: 1, cost_bits: 0x40400000, limit_group: 2, family: 18 }, // 91
    SkillParam { rank: 2, cost_bits: 0x40900000, limit_group: 2, family: 18 }, // 92
    SkillParam { rank: 3, cost_bits: 0x40C00000, limit_group: 2, family: 18 }, // 93
    SkillParam { rank: 4, cost_bits: 0x40F00000, limit_group: 2, family: 18 }, // 94
    SkillParam { rank: 1, cost_bits: 0x40666666, limit_group: 2, family: 19 }, // 95
    SkillParam { rank: 2, cost_bits: 0x40C33333, limit_group: 2, family: 19 }, // 96
    SkillParam { rank: 3, cost_bits: 0x4109999A, limit_group: 2, family: 19 }, // 97
    SkillParam { rank: 4, cost_bits: 0x4131999A, limit_group: 2, family: 19 }, // 98
    SkillParam { rank: 1, cost_bits: 0x409CCCCD, limit_group: -1, family: 20 }, // 99
    SkillParam { rank: 2, cost_bits: 0x40F9999A, limit_group: -1, family: 20 }, // 100
    SkillParam { rank: 3, cost_bits: 0x412B3333, limit_group: -1, family: 20 }, // 101
    SkillParam { rank: 4, cost_bits: 0x4159999A, limit_group: -1, family: 20 }, // 102
    SkillParam { rank: 1, cost_bits: 0x40D9999A, limit_group: 1, family: 21 }, // 103
    SkillParam { rank: 2, cost_bits: 0x41591111, limit_group: 1, family: 21 }, // 104
    SkillParam { rank: 3, cost_bits: 0x41A2AAAB, limit_group: 1, family: 21 }, // 105
    SkillParam { rank: 4, cost_bits: 0x41D8CCCD, limit_group: 1, family: 21 }, // 106
    SkillParam { rank: -1, cost_bits: 0x41580000, limit_group: 1, family: 21 }, // 107
    SkillParam { rank: -2, cost_bits: 0x41E33333, limit_group: 1, family: 21 }, // 108
    SkillParam { rank: 1, cost_bits: 0x40900000, limit_group: 1, family: 22 }, // 109
    SkillParam { rank: 2, cost_bits: 0x41066666, limit_group: 1, family: 22 }, // 110
    SkillParam { rank: 3, cost_bits: 0x4144CCCD, limit_group: 1, family: 22 }, // 111
    SkillParam { rank: 4, cost_bits: 0x4181999A, limit_group: 1, family: 22 }, // 112
    SkillParam { rank: -1, cost_bits: 0x4101999A, limit_group: 1, family: 22 }, // 113
    SkillParam { rank: -2, cost_bits: 0x41973333, limit_group: 1, family: 22 }, // 114
    SkillParam { rank: 1, cost_bits: 0x40400000, limit_group: -1, family: 23 }, // 115
    SkillParam { rank: 2, cost_bits: 0x40C00000, limit_group: -1, family: 23 }, // 116
    SkillParam { rank: 3, cost_bits: 0x41100000, limit_group: -1, family: 23 }, // 117
    SkillParam { rank: 4, cost_bits: 0x41400000, limit_group: -1, family: 23 }, // 118
    SkillParam { rank: 1, cost_bits: 0x40B9999A, limit_group: -1, family: 24 }, // 119
    SkillParam { rank: 2, cost_bits: 0x411AAAAB, limit_group: -1, family: 24 }, // 120
    SkillParam { rank: 3, cost_bits: 0x41588889, limit_group: -1, family: 24 }, // 121
    SkillParam { rank: 4, cost_bits: 0x418B3333, limit_group: -1, family: 24 }, // 122
    SkillParam { rank: -1, cost_bits: 0x40E00000, limit_group: -1, family: 24 }, // 123
    SkillParam { rank: -2, cost_bits: 0x411B3333, limit_group: -1, family: 24 }, // 124
    SkillParam { rank: -3, cost_bits: 0x41466666, limit_group: -1, family: 24 }, // 125
    SkillParam { rank: -4, cost_bits: 0x4171999A, limit_group: -1, family: 24 }, // 126
    SkillParam { rank: 1, cost_bits: 0x40D9999A, limit_group: 1, family: 25 }, // 127
    SkillParam { rank: 2, cost_bits: 0x413BA83B, limit_group: 1, family: 25 }, // 128
    SkillParam { rank: 3, cost_bits: 0x418541D4, limit_group: 1, family: 25 }, // 129
    SkillParam { rank: 4, cost_bits: 0x41ACAF8B, limit_group: 1, family: 25 }, // 130
    SkillParam { rank: 5, cost_bits: 0x41D41D42, limit_group: 1, family: 25 }, // 131
    SkillParam { rank: 6, cost_bits: 0x41FB8AF9, limit_group: 1, family: 25 }, // 132
    SkillParam { rank: 7, cost_bits: 0x42117C58, limit_group: 1, family: 25 }, // 133
    SkillParam { rank: 8, cost_bits: 0x42253333, limit_group: 1, family: 25 }, // 134
    SkillParam { rank: -1, cost_bits: 0x41700000, limit_group: 1, family: 25 }, // 135
    SkillParam { rank: -2, cost_bits: 0x41BAAAAB, limit_group: 1, family: 25 }, // 136
    SkillParam { rank: -3, cost_bits: 0x41FD5555, limit_group: 1, family: 25 }, // 137
    SkillParam { rank: -4, cost_bits: 0x42200000, limit_group: 1, family: 25 }, // 138
    SkillParam { rank: 1, cost_bits: 0x40E66666, limit_group: -1, family: 26 }, // 139
    SkillParam { rank: 2, cost_bits: 0x4119999A, limit_group: -1, family: 26 }, // 140
    SkillParam { rank: 3, cost_bits: 0x41400000, limit_group: -1, family: 26 }, // 141
    SkillParam { rank: 4, cost_bits: 0x41666666, limit_group: -1, family: 26 }, // 142
    SkillParam { rank: 1, cost_bits: 0x4099999A, limit_group: -1, family: 27 }, // 143
    SkillParam { rank: 2, cost_bits: 0x41133333, limit_group: -1, family: 27 }, // 144
    SkillParam { rank: 3, cost_bits: 0x4159999A, limit_group: -1, family: 27 }, // 145
    SkillParam { rank: 4, cost_bits: 0x41900000, limit_group: -1, family: 27 }, // 146
    SkillParam { rank: 1, cost_bits: 0x40333333, limit_group: 3, family: 28 }, // 147
    SkillParam { rank: 2, cost_bits: 0x40922222, limit_group: 3, family: 28 }, // 148
    SkillParam { rank: 3, cost_bits: 0x40CAAAAB, limit_group: 3, family: 28 }, // 149
    SkillParam { rank: 4, cost_bits: 0x4101999A, limit_group: 3, family: 28 }, // 150
    SkillParam { rank: 1, cost_bits: 0x40666666, limit_group: 3, family: 29 }, // 151
    SkillParam { rank: 2, cost_bits: 0x40D33333, limit_group: 3, family: 29 }, // 152
    SkillParam { rank: 3, cost_bits: 0x4119999A, limit_group: 3, family: 29 }, // 153
    SkillParam { rank: 4, cost_bits: 0x4149999A, limit_group: 3, family: 29 }, // 154
    SkillParam { rank: 1, cost_bits: 0x40866666, limit_group: 3, family: 30 }, // 155
    SkillParam { rank: 2, cost_bits: 0x40EDDDDE, limit_group: 3, family: 30 }, // 156
    SkillParam { rank: 3, cost_bits: 0x412AAAAB, limit_group: 3, family: 30 }, // 157
    SkillParam { rank: 4, cost_bits: 0x415E6666, limit_group: 3, family: 30 }, // 158
    SkillParam { rank: 1, cost_bits: 0x40F66666, limit_group: 3, family: 31 }, // 159
    SkillParam { rank: 2, cost_bits: 0x41180000, limit_group: 3, family: 31 }, // 160
    SkillParam { rank: 3, cost_bits: 0x4134CCCD, limit_group: 3, family: 31 }, // 161
    SkillParam { rank: 4, cost_bits: 0x4151999A, limit_group: 3, family: 31 }, // 162
    SkillParam { rank: 1, cost_bits: 0x40533333, limit_group: 3, family: 32 }, // 163
    SkillParam { rank: 2, cost_bits: 0x40CCCCCD, limit_group: 3, family: 32 }, // 164
    SkillParam { rank: 3, cost_bits: 0x41180000, limit_group: 3, family: 32 }, // 165
    SkillParam { rank: 4, cost_bits: 0x4149999A, limit_group: 3, family: 32 }, // 166
    SkillParam { rank: 1, cost_bits: 0x40533333, limit_group: 3, family: 33 }, // 167
    SkillParam { rank: 2, cost_bits: 0x40CCCCCD, limit_group: 3, family: 33 }, // 168
    SkillParam { rank: 3, cost_bits: 0x41180000, limit_group: 3, family: 33 }, // 169
    SkillParam { rank: 4, cost_bits: 0x4149999A, limit_group: 3, family: 33 }, // 170
    SkillParam { rank: 1, cost_bits: 0x40666666, limit_group: 3, family: 34 }, // 171
    SkillParam { rank: 2, cost_bits: 0x40C9999A, limit_group: 3, family: 34 }, // 172
    SkillParam { rank: 3, cost_bits: 0x41100000, limit_group: 3, family: 34 }, // 173
    SkillParam { rank: 4, cost_bits: 0x413B3333, limit_group: 3, family: 34 }, // 174
    SkillParam { rank: 1, cost_bits: 0x41133333, limit_group: 3, family: 35 }, // 175
    SkillParam { rank: 2, cost_bits: 0x4139999A, limit_group: 3, family: 35 }, // 176
    SkillParam { rank: 3, cost_bits: 0x41600000, limit_group: 3, family: 35 }, // 177
    SkillParam { rank: 4, cost_bits: 0x41833333, limit_group: 3, family: 35 }, // 178
    SkillParam { rank: 1, cost_bits: 0x40C9999A, limit_group: 5, family: 36 }, // 179
    SkillParam { rank: 2, cost_bits: 0x4130CCCD, limit_group: 5, family: 36 }, // 180
    SkillParam { rank: 3, cost_bits: 0x417CCCCD, limit_group: 5, family: 36 }, // 181
    SkillParam { rank: -1, cost_bits: 0x40ACCCCD, limit_group: 6, family: 36 }, // 182
    SkillParam { rank: -2, cost_bits: 0x41066666, limit_group: 6, family: 36 }, // 183
    SkillParam { rank: -3, cost_bits: 0x41366666, limit_group: 6, family: 36 }, // 184
    SkillParam { rank: 1, cost_bits: 0x40ACCCCD, limit_group: 7, family: 37 }, // 185
    SkillParam { rank: 2, cost_bits: 0x41080000, limit_group: 7, family: 37 }, // 186
    SkillParam { rank: 3, cost_bits: 0x4139999A, limit_group: 7, family: 37 }, // 187
    SkillParam { rank: -1, cost_bits: 0x40866666, limit_group: 7, family: 37 }, // 188
    SkillParam { rank: -2, cost_bits: 0x40ECCCCD, limit_group: 7, family: 37 }, // 189
    SkillParam { rank: -3, cost_bits: 0x4129999A, limit_group: 7, family: 37 }, // 190
    SkillParam { rank: 1, cost_bits: 0x419A6666, limit_group: 0, family: 38 }, // 191
    SkillParam { rank: 1, cost_bits: 0x4099999A, limit_group: -1, family: 39 }, // 192
    SkillParam { rank: -1, cost_bits: 0x41000000, limit_group: 4, family: 40 }, // 193
    SkillParam { rank: -2, cost_bits: 0x41400000, limit_group: 4, family: 40 }, // 194
    SkillParam { rank: -3, cost_bits: 0x41800000, limit_group: 4, family: 40 }, // 195
    SkillParam { rank: 1, cost_bits: 0x4079999A, limit_group: 4, family: 41 }, // 196
    SkillParam { rank: 2, cost_bits: 0x40B33333, limit_group: 4, family: 41 }, // 197
    SkillParam { rank: 3, cost_bits: 0x40E9999A, limit_group: 4, family: 41 }, // 198
    SkillParam { rank: 4, cost_bits: 0x41100000, limit_group: 4, family: 41 }, // 199
    SkillParam { rank: 5, cost_bits: 0x412B3333, limit_group: 4, family: 41 }, // 200
    SkillParam { rank: 6, cost_bits: 0x41466666, limit_group: 4, family: 41 }, // 201
    SkillParam { rank: 1, cost_bits: 0x40600000, limit_group: 4, family: 42 }, // 202
    SkillParam { rank: 2, cost_bits: 0x40A80000, limit_group: 4, family: 42 }, // 203
    SkillParam { rank: 3, cost_bits: 0x40E00000, limit_group: 4, family: 42 }, // 204
    SkillParam { rank: 1, cost_bits: 0x40900000, limit_group: 4, family: 43 }, // 205
    SkillParam { rank: 2, cost_bits: 0x40E851EC, limit_group: 4, family: 43 }, // 206
    SkillParam { rank: 3, cost_bits: 0x412051EC, limit_group: 4, family: 43 }, // 207
    SkillParam { rank: 4, cost_bits: 0x414C7AE1, limit_group: 4, family: 43 }, // 208
    SkillParam { rank: 5, cost_bits: 0x4178A3D7, limit_group: 4, family: 43 }, // 209
    SkillParam { rank: 6, cost_bits: 0x41926666, limit_group: 4, family: 43 }, // 210
    SkillParam { rank: -1, cost_bits: 0x411B3333, limit_group: 4, family: 43 }, // 211
    SkillParam { rank: -2, cost_bits: 0x414EEEEF, limit_group: 4, family: 43 }, // 212
    SkillParam { rank: -3, cost_bits: 0x41815555, limit_group: 4, family: 43 }, // 213
    SkillParam { rank: -4, cost_bits: 0x419B3333, limit_group: 4, family: 43 }, // 214
    SkillParam { rank: 1, cost_bits: 0x40800000, limit_group: -1, family: 44 }, // 215
    SkillParam { rank: 2, cost_bits: 0x41000000, limit_group: -1, family: 44 }, // 216
    SkillParam { rank: 3, cost_bits: 0x41400000, limit_group: -1, family: 44 }, // 217
    SkillParam { rank: -1, cost_bits: 0x40400000, limit_group: -1, family: 44 }, // 218
    SkillParam { rank: -2, cost_bits: 0x40900000, limit_group: -1, family: 44 }, // 219
    SkillParam { rank: -3, cost_bits: 0x40C00000, limit_group: -1, family: 44 }, // 220
];

pub const WEAPON_NAMES: [&str; 108] = [
    "First Blade", // 0
    "Burst Blade", // 1
    "Viper Blade", // 2
    "Crusader Blade", // 3
    "Royal Blade", // 4
    "Optical Blade", // 5
    "Samurai Blade", // 6
    "Bullet Blade", // 7
    "Aquarius Blade", // 8
    "Aurum Blade", // 9
    "Palutena Blade", // 10
    "Gaol Blade", // 11
    "Insight Staff", // 12
    "Orb Staff", // 13
    "Rose Staff", // 14
    "Knuckle Staff", // 15
    "Ancient Staff", // 16
    "Lancer Staff", // 17
    "Flintlock Staff", // 18
    "Somewhat Staff", // 19
    "Scorpio Staff", // 20
    "Laser Staff", // 21
    "Dark Pit Staff", // 22
    "Thanatos Staff", // 23
    "Tiger Claws", // 24
    "Wolf Claws", // 25
    "Bear Claws", // 26
    "Brawler Claws", // 27
    "Stealth Claws", // 28
    "Hedgehog Claws", // 29
    "Raptor Claws", // 30
    "Artillery Claws", // 31
    "Cancer Claws", // 32
    "Beam Claws", // 33
    "Viridi Claws", // 34
    "Pandora Claws", // 35
    "Fortune Bow", // 36
    "Silver Bow", // 37
    "Meteor Bow", // 38
    "Divine Bow", // 39
    "Darkness Bow", // 40
    "Crystal Bow", // 41
    "Angel Bow", // 42
    "Hawkeye Bow", // 43
    "Sagittarius Bow", // 44
    "Aurum Bow", // 45
    "Palutena Bow", // 46
    "Phosphora Bow", // 47
    "Violet Palm", // 48
    "Burning Palm", // 49
    "Needle Palm", // 50
    "Midnight Palm", // 51
    "Cursed Palm", // 52
    "Cutter Palm", // 53
    "Pudgy Palm", // 54
    "Ninja Palm", // 55
    "Virgo Palm", // 56
    "Aurum Palm", // 57
    "Viridi Palm", // 58
    "Great Reaper Palm", // 59
    "Ore Club", // 60
    "Babel Club", // 61
    "Skyscraper Club", // 62
    "Atlas Club", // 63
    "Earthmaul Club", // 64
    "Ogre Club", // 65
    "Halo Club", // 66
    "Black Club", // 67
    "Capricorn Club", // 68
    "Aurum Club", // 69
    "Hewdraw Club", // 70
    "Magnus Club", // 71
    "EZ Cannon", // 72
    "Ball Cannon", // 73
    "Predator Cannon", // 74
    "Poseidon Cannon", // 75
    "Fireworks Cannon", // 76
    "Rail Cannon", // 77
    "Dynamo Cannon", // 78
    "Doom Cannon", // 79
    "Leo Cannon", // 80
    "Sonic Cannon", // 81
    "Twinbellows Cannon", // 82
    "Cragalanche Cannon", // 83
    "Standard Orbitars", // 84
    "Guardian Orbitars", // 85
    "Shock Orbitars", // 86
    "Eyetrack Orbitars", // 87
    "Fairy Orbitars", // 88
    "Paw Pad Orbitars", // 89
    "Jetstream Orbitars", // 90
    "Boom Orbitars", // 91
    "Gemini Orbitars", // 92
    "Aurum Orbitars", // 93
    "Centurion Orbitars", // 94
    "Arlon Orbitars", // 95
    "Crusher Arm", // 96
    "Compact Arm", // 97
    "Electroshock Arm", // 98
    "Volcano Arm", // 99
    "Drill Arm", // 100
    "Bomber Arm", // 101
    "Bowl Arm", // 102
    "End-All Arm", // 103
    "Taurus Arm", // 104
    "Upperdash Arm", // 105
    "Kraken Arm", // 106
    "Phoenix Arm", // 107
];
