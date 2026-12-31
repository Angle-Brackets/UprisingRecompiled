// Generated from retail USA build/extract/romfs/us/1.arc (json/02.json), 0.arc (03.bin), and code.bin (0x00CA8260).
// Bit-for-bit mirror of crates/kiu-common/src/streetpass_tables.rs.

export interface CapParam {
  readonly rank: number;
  readonly costBits: number;
  readonly limitGroup: number;
}

export interface SkillParam {
  readonly rank: number;
  readonly costBits: number;
  readonly limitGroup: number;
  readonly family: number;
}

export const STAR_PARAMS: readonly CapParam[] = [
  { rank: 0, costBits: 0x00000000, limitGroup: -1 }, // 0
  { rank: 1, costBits: 0x40D9999A, limitGroup: 12 }, // 1
  { rank: 2, costBits: 0x41294F21, limitGroup: 12 }, // 2
  { rank: 3, costBits: 0x4165D174, limitGroup: 12 }, // 3
  { rank: 4, costBits: 0x419129E4, limitGroup: 12 }, // 4
  { rank: 5, costBits: 0x41AF6B0E, limitGroup: 12 }, // 5
  { rank: 6, costBits: 0x41CDAC38, limitGroup: 12 }, // 6
  { rank: 7, costBits: 0x41EBED62, limitGroup: 12 }, // 7
  { rank: 8, costBits: 0x42051746, limitGroup: 12 }, // 8
  { rank: 9, costBits: 0x421437DB, limitGroup: 12 }, // 9
  { rank: 10, costBits: 0x42235870, limitGroup: 12 }, // 10
  { rank: 11, costBits: 0x42327905, limitGroup: 12 }, // 11
  { rank: 12, costBits: 0x4241999A, limitGroup: 12 }, // 12
  { rank: -1, costBits: 0x4169999A, limitGroup: 12 }, // 13
  { rank: -2, costBits: 0x41C11111, limitGroup: 12 }, // 14
  { rank: -3, costBits: 0x4206AAAB, limitGroup: 12 }, // 15
  { rank: -4, costBits: 0x422CCCCD, limitGroup: 12 }, // 16
  { rank: 1, costBits: 0x40900000, limitGroup: 13 }, // 17
  { rank: 2, costBits: 0x40E3C825, limitGroup: 13 }, // 18
  { rank: 3, costBits: 0x411BC825, limitGroup: 13 }, // 19
  { rank: 4, costBits: 0x4145AC38, limitGroup: 13 }, // 20
  { rank: 5, costBits: 0x416F904A, limitGroup: 13 }, // 21
  { rank: 6, costBits: 0x418CBA2F, limitGroup: 13 }, // 22
  { rank: 7, costBits: 0x41A1AC38, limitGroup: 13 }, // 23
  { rank: 8, costBits: 0x41B69E41, limitGroup: 13 }, // 24
  { rank: 9, costBits: 0x41CB904A, limitGroup: 13 }, // 25
  { rank: 10, costBits: 0x41E08254, limitGroup: 13 }, // 26
  { rank: 11, costBits: 0x41F5745D, limitGroup: 13 }, // 27
  { rank: 12, costBits: 0x42053333, limitGroup: 13 }, // 28
  { rank: -1, costBits: 0x411B3333, limitGroup: 13 }, // 29
  { rank: -2, costBits: 0x41844444, limitGroup: 13 }, // 30
  { rank: -3, costBits: 0x41BAEEEF, limitGroup: 13 }, // 31
  { rank: -4, costBits: 0x41F1999A, limitGroup: 13 }, // 32
];

export const SKILL_PARAMS: readonly SkillParam[] = [
  { rank: 0, costBits: 0x00000000, limitGroup: -1, family: 0 }, // 0
  { rank: 1, costBits: 0x40866666, limitGroup: 10, family: 1 }, // 1
  { rank: 2, costBits: 0x40E66666, limitGroup: 10, family: 1 }, // 2
  { rank: 3, costBits: 0x41233333, limitGroup: 10, family: 1 }, // 3
  { rank: 4, costBits: 0x41533333, limitGroup: 10, family: 1 }, // 4
  { rank: -1, costBits: 0x40B9999A, limitGroup: 10, family: 1 }, // 5
  { rank: -2, costBits: 0x4139999A, limitGroup: 10, family: 1 }, // 6
  { rank: 1, costBits: 0x40C00000, limitGroup: 11, family: 2 }, // 7
  { rank: 2, costBits: 0x4129999A, limitGroup: 11, family: 2 }, // 8
  { rank: 3, costBits: 0x41733333, limitGroup: 11, family: 2 }, // 9
  { rank: 4, costBits: 0x419E6666, limitGroup: 11, family: 2 }, // 10
  { rank: -1, costBits: 0x4121999A, limitGroup: 11, family: 2 }, // 11
  { rank: -2, costBits: 0x41A0CCCD, limitGroup: 11, family: 2 }, // 12
  { rank: 1, costBits: 0x40A33333, limitGroup: 11, family: 3 }, // 13
  { rank: 2, costBits: 0x410AAAAB, limitGroup: 11, family: 3 }, // 14
  { rank: 3, costBits: 0x4143BBBC, limitGroup: 11, family: 3 }, // 15
  { rank: 4, costBits: 0x417CCCCD, limitGroup: 11, family: 3 }, // 16
  { rank: 1, costBits: 0x40900000, limitGroup: 11, family: 4 }, // 17
  { rank: 2, costBits: 0x40F33333, limitGroup: 11, family: 4 }, // 18
  { rank: 3, costBits: 0x412B3333, limitGroup: 11, family: 4 }, // 19
  { rank: 4, costBits: 0x415CCCCD, limitGroup: 11, family: 4 }, // 20
  { rank: 1, costBits: 0x4099999A, limitGroup: 11, family: 5 }, // 21
  { rank: 2, costBits: 0x41022222, limitGroup: 11, family: 5 }, // 22
  { rank: 3, costBits: 0x41377777, limitGroup: 11, family: 5 }, // 23
  { rank: 4, costBits: 0x416CCCCD, limitGroup: 11, family: 5 }, // 24
  { rank: 1, costBits: 0x40666666, limitGroup: 8, family: 6 }, // 25
  { rank: 2, costBits: 0x40BCCCCD, limitGroup: 8, family: 6 }, // 26
  { rank: 3, costBits: 0x41033333, limitGroup: 8, family: 6 }, // 27
  { rank: 4, costBits: 0x41280000, limitGroup: 8, family: 6 }, // 28
  { rank: -1, costBits: 0x40933333, limitGroup: 8, family: 6 }, // 29
  { rank: -2, costBits: 0x41133333, limitGroup: 8, family: 6 }, // 30
  { rank: 1, costBits: 0x4099999A, limitGroup: 9, family: 7 }, // 31
  { rank: 2, costBits: 0x40F9999A, limitGroup: 9, family: 7 }, // 32
  { rank: 3, costBits: 0x412CCCCD, limitGroup: 9, family: 7 }, // 33
  { rank: 4, costBits: 0x415CCCCD, limitGroup: 9, family: 7 }, // 34
  { rank: -1, costBits: 0x41066666, limitGroup: 9, family: 7 }, // 35
  { rank: -2, costBits: 0x41866666, limitGroup: 9, family: 7 }, // 36
  { rank: 1, costBits: 0x4079999A, limitGroup: 9, family: 8 }, // 37
  { rank: 2, costBits: 0x40CDDDDE, limitGroup: 9, family: 8 }, // 38
  { rank: 3, costBits: 0x410F7777, limitGroup: 9, family: 8 }, // 39
  { rank: 4, costBits: 0x41380000, limitGroup: 9, family: 8 }, // 40
  { rank: 1, costBits: 0x4079999A, limitGroup: 9, family: 9 }, // 41
  { rank: 2, costBits: 0x40CDDDDE, limitGroup: 9, family: 9 }, // 42
  { rank: 3, costBits: 0x410F7777, limitGroup: 9, family: 9 }, // 43
  { rank: 4, costBits: 0x41380000, limitGroup: 9, family: 9 }, // 44
  { rank: 1, costBits: 0x4079999A, limitGroup: 9, family: 10 }, // 45
  { rank: 2, costBits: 0x40CDDDDE, limitGroup: 9, family: 10 }, // 46
  { rank: 3, costBits: 0x410F7777, limitGroup: 9, family: 10 }, // 47
  { rank: 4, costBits: 0x41380000, limitGroup: 9, family: 10 }, // 48
  { rank: 1, costBits: 0x40866666, limitGroup: -1, family: 11 }, // 49
  { rank: 2, costBits: 0x40DEEEEF, limitGroup: -1, family: 11 }, // 50
  { rank: 3, costBits: 0x411BBBBC, limitGroup: -1, family: 11 }, // 51
  { rank: 4, costBits: 0x41480000, limitGroup: -1, family: 11 }, // 52
  { rank: -1, costBits: 0x40B9999A, limitGroup: -1, family: 11 }, // 53
  { rank: -2, costBits: 0x4139999A, limitGroup: -1, family: 11 }, // 54
  { rank: 1, costBits: 0x40666666, limitGroup: -1, family: 12 }, // 55
  { rank: 2, costBits: 0x40B77777, limitGroup: -1, family: 12 }, // 56
  { rank: 3, costBits: 0x40FBBBBC, limitGroup: -1, family: 12 }, // 57
  { rank: 4, costBits: 0x41200000, limitGroup: -1, family: 12 }, // 58
  { rank: -1, costBits: 0x40A00000, limitGroup: -1, family: 12 }, // 59
  { rank: -2, costBits: 0x41200000, limitGroup: -1, family: 12 }, // 60
  { rank: 1, costBits: 0x40D33333, limitGroup: -1, family: 13 }, // 61
  { rank: 2, costBits: 0x4149999A, limitGroup: -1, family: 13 }, // 62
  { rank: 3, costBits: 0x4194CCCD, limitGroup: -1, family: 13 }, // 63
  { rank: 4, costBits: 0x41C4CCCD, limitGroup: -1, family: 13 }, // 64
  { rank: 1, costBits: 0x412CCCCD, limitGroup: -1, family: 14 }, // 65
  { rank: 2, costBits: 0x41926666, limitGroup: -1, family: 14 }, // 66
  { rank: 3, costBits: 0x41CE6666, limitGroup: -1, family: 14 }, // 67
  { rank: 4, costBits: 0x42053333, limitGroup: -1, family: 14 }, // 68
  { rank: 1, costBits: 0x40833333, limitGroup: 14, family: 15 }, // 69
  { rank: 2, costBits: 0x4106147B, limitGroup: 14, family: 15 }, // 70
  { rank: 3, costBits: 0x414A8F5C, limitGroup: 14, family: 15 }, // 71
  { rank: 4, costBits: 0x4187851F, limitGroup: 14, family: 15 }, // 72
  { rank: 5, costBits: 0x41A9C28F, limitGroup: 14, family: 15 }, // 73
  { rank: 6, costBits: 0x41CC0000, limitGroup: 14, family: 15 }, // 74
  { rank: -1, costBits: 0x40ECCCCD, limitGroup: 14, family: 15 }, // 75
  { rank: -2, costBits: 0x4165DDDE, limitGroup: 14, family: 15 }, // 76
  { rank: -3, costBits: 0x41AAAAAB, limitGroup: 14, family: 15 }, // 77
  { rank: -4, costBits: 0x41E26666, limitGroup: 14, family: 15 }, // 78
  { rank: 1, costBits: 0x40ACCCCD, limitGroup: 15, family: 16 }, // 79
  { rank: 2, costBits: 0x41022222, limitGroup: 15, family: 16 }, // 80
  { rank: 3, costBits: 0x412DDDDE, limitGroup: 15, family: 16 }, // 81
  { rank: 4, costBits: 0x4159999A, limitGroup: 15, family: 16 }, // 82
  { rank: 1, costBits: 0x40866666, limitGroup: 2, family: 17 }, // 83
  { rank: 2, costBits: 0x40F9999A, limitGroup: 2, family: 17 }, // 84
  { rank: 3, costBits: 0x41366666, limitGroup: 2, family: 17 }, // 85
  { rank: 4, costBits: 0x41700000, limitGroup: 2, family: 17 }, // 86
  { rank: -1, costBits: 0x41200000, limitGroup: 2, family: 17 }, // 87
  { rank: -2, costBits: 0x41800000, limitGroup: 2, family: 17 }, // 88
  { rank: -3, costBits: 0x41B00000, limitGroup: 2, family: 17 }, // 89
  { rank: -4, costBits: 0x41E00000, limitGroup: 2, family: 17 }, // 90
  { rank: 1, costBits: 0x40400000, limitGroup: 2, family: 18 }, // 91
  { rank: 2, costBits: 0x40900000, limitGroup: 2, family: 18 }, // 92
  { rank: 3, costBits: 0x40C00000, limitGroup: 2, family: 18 }, // 93
  { rank: 4, costBits: 0x40F00000, limitGroup: 2, family: 18 }, // 94
  { rank: 1, costBits: 0x40666666, limitGroup: 2, family: 19 }, // 95
  { rank: 2, costBits: 0x40C33333, limitGroup: 2, family: 19 }, // 96
  { rank: 3, costBits: 0x4109999A, limitGroup: 2, family: 19 }, // 97
  { rank: 4, costBits: 0x4131999A, limitGroup: 2, family: 19 }, // 98
  { rank: 1, costBits: 0x409CCCCD, limitGroup: -1, family: 20 }, // 99
  { rank: 2, costBits: 0x40F9999A, limitGroup: -1, family: 20 }, // 100
  { rank: 3, costBits: 0x412B3333, limitGroup: -1, family: 20 }, // 101
  { rank: 4, costBits: 0x4159999A, limitGroup: -1, family: 20 }, // 102
  { rank: 1, costBits: 0x40D9999A, limitGroup: 1, family: 21 }, // 103
  { rank: 2, costBits: 0x41591111, limitGroup: 1, family: 21 }, // 104
  { rank: 3, costBits: 0x41A2AAAB, limitGroup: 1, family: 21 }, // 105
  { rank: 4, costBits: 0x41D8CCCD, limitGroup: 1, family: 21 }, // 106
  { rank: -1, costBits: 0x41580000, limitGroup: 1, family: 21 }, // 107
  { rank: -2, costBits: 0x41E33333, limitGroup: 1, family: 21 }, // 108
  { rank: 1, costBits: 0x40900000, limitGroup: 1, family: 22 }, // 109
  { rank: 2, costBits: 0x41066666, limitGroup: 1, family: 22 }, // 110
  { rank: 3, costBits: 0x4144CCCD, limitGroup: 1, family: 22 }, // 111
  { rank: 4, costBits: 0x4181999A, limitGroup: 1, family: 22 }, // 112
  { rank: -1, costBits: 0x4101999A, limitGroup: 1, family: 22 }, // 113
  { rank: -2, costBits: 0x41973333, limitGroup: 1, family: 22 }, // 114
  { rank: 1, costBits: 0x40400000, limitGroup: -1, family: 23 }, // 115
  { rank: 2, costBits: 0x40C00000, limitGroup: -1, family: 23 }, // 116
  { rank: 3, costBits: 0x41100000, limitGroup: -1, family: 23 }, // 117
  { rank: 4, costBits: 0x41400000, limitGroup: -1, family: 23 }, // 118
  { rank: 1, costBits: 0x40B9999A, limitGroup: -1, family: 24 }, // 119
  { rank: 2, costBits: 0x411AAAAB, limitGroup: -1, family: 24 }, // 120
  { rank: 3, costBits: 0x41588889, limitGroup: -1, family: 24 }, // 121
  { rank: 4, costBits: 0x418B3333, limitGroup: -1, family: 24 }, // 122
  { rank: -1, costBits: 0x40E00000, limitGroup: -1, family: 24 }, // 123
  { rank: -2, costBits: 0x411B3333, limitGroup: -1, family: 24 }, // 124
  { rank: -3, costBits: 0x41466666, limitGroup: -1, family: 24 }, // 125
  { rank: -4, costBits: 0x4171999A, limitGroup: -1, family: 24 }, // 126
  { rank: 1, costBits: 0x40D9999A, limitGroup: 1, family: 25 }, // 127
  { rank: 2, costBits: 0x413BA83B, limitGroup: 1, family: 25 }, // 128
  { rank: 3, costBits: 0x418541D4, limitGroup: 1, family: 25 }, // 129
  { rank: 4, costBits: 0x41ACAF8B, limitGroup: 1, family: 25 }, // 130
  { rank: 5, costBits: 0x41D41D42, limitGroup: 1, family: 25 }, // 131
  { rank: 6, costBits: 0x41FB8AF9, limitGroup: 1, family: 25 }, // 132
  { rank: 7, costBits: 0x42117C58, limitGroup: 1, family: 25 }, // 133
  { rank: 8, costBits: 0x42253333, limitGroup: 1, family: 25 }, // 134
  { rank: -1, costBits: 0x41700000, limitGroup: 1, family: 25 }, // 135
  { rank: -2, costBits: 0x41BAAAAB, limitGroup: 1, family: 25 }, // 136
  { rank: -3, costBits: 0x41FD5555, limitGroup: 1, family: 25 }, // 137
  { rank: -4, costBits: 0x42200000, limitGroup: 1, family: 25 }, // 138
  { rank: 1, costBits: 0x40E66666, limitGroup: -1, family: 26 }, // 139
  { rank: 2, costBits: 0x4119999A, limitGroup: -1, family: 26 }, // 140
  { rank: 3, costBits: 0x41400000, limitGroup: -1, family: 26 }, // 141
  { rank: 4, costBits: 0x41666666, limitGroup: -1, family: 26 }, // 142
  { rank: 1, costBits: 0x4099999A, limitGroup: -1, family: 27 }, // 143
  { rank: 2, costBits: 0x41133333, limitGroup: -1, family: 27 }, // 144
  { rank: 3, costBits: 0x4159999A, limitGroup: -1, family: 27 }, // 145
  { rank: 4, costBits: 0x41900000, limitGroup: -1, family: 27 }, // 146
  { rank: 1, costBits: 0x40333333, limitGroup: 3, family: 28 }, // 147
  { rank: 2, costBits: 0x40922222, limitGroup: 3, family: 28 }, // 148
  { rank: 3, costBits: 0x40CAAAAB, limitGroup: 3, family: 28 }, // 149
  { rank: 4, costBits: 0x4101999A, limitGroup: 3, family: 28 }, // 150
  { rank: 1, costBits: 0x40666666, limitGroup: 3, family: 29 }, // 151
  { rank: 2, costBits: 0x40D33333, limitGroup: 3, family: 29 }, // 152
  { rank: 3, costBits: 0x4119999A, limitGroup: 3, family: 29 }, // 153
  { rank: 4, costBits: 0x4149999A, limitGroup: 3, family: 29 }, // 154
  { rank: 1, costBits: 0x40866666, limitGroup: 3, family: 30 }, // 155
  { rank: 2, costBits: 0x40EDDDDE, limitGroup: 3, family: 30 }, // 156
  { rank: 3, costBits: 0x412AAAAB, limitGroup: 3, family: 30 }, // 157
  { rank: 4, costBits: 0x415E6666, limitGroup: 3, family: 30 }, // 158
  { rank: 1, costBits: 0x40F66666, limitGroup: 3, family: 31 }, // 159
  { rank: 2, costBits: 0x41180000, limitGroup: 3, family: 31 }, // 160
  { rank: 3, costBits: 0x4134CCCD, limitGroup: 3, family: 31 }, // 161
  { rank: 4, costBits: 0x4151999A, limitGroup: 3, family: 31 }, // 162
  { rank: 1, costBits: 0x40533333, limitGroup: 3, family: 32 }, // 163
  { rank: 2, costBits: 0x40CCCCCD, limitGroup: 3, family: 32 }, // 164
  { rank: 3, costBits: 0x41180000, limitGroup: 3, family: 32 }, // 165
  { rank: 4, costBits: 0x4149999A, limitGroup: 3, family: 32 }, // 166
  { rank: 1, costBits: 0x40533333, limitGroup: 3, family: 33 }, // 167
  { rank: 2, costBits: 0x40CCCCCD, limitGroup: 3, family: 33 }, // 168
  { rank: 3, costBits: 0x41180000, limitGroup: 3, family: 33 }, // 169
  { rank: 4, costBits: 0x4149999A, limitGroup: 3, family: 33 }, // 170
  { rank: 1, costBits: 0x40666666, limitGroup: 3, family: 34 }, // 171
  { rank: 2, costBits: 0x40C9999A, limitGroup: 3, family: 34 }, // 172
  { rank: 3, costBits: 0x41100000, limitGroup: 3, family: 34 }, // 173
  { rank: 4, costBits: 0x413B3333, limitGroup: 3, family: 34 }, // 174
  { rank: 1, costBits: 0x41133333, limitGroup: 3, family: 35 }, // 175
  { rank: 2, costBits: 0x4139999A, limitGroup: 3, family: 35 }, // 176
  { rank: 3, costBits: 0x41600000, limitGroup: 3, family: 35 }, // 177
  { rank: 4, costBits: 0x41833333, limitGroup: 3, family: 35 }, // 178
  { rank: 1, costBits: 0x40C9999A, limitGroup: 5, family: 36 }, // 179
  { rank: 2, costBits: 0x4130CCCD, limitGroup: 5, family: 36 }, // 180
  { rank: 3, costBits: 0x417CCCCD, limitGroup: 5, family: 36 }, // 181
  { rank: -1, costBits: 0x40ACCCCD, limitGroup: 6, family: 36 }, // 182
  { rank: -2, costBits: 0x41066666, limitGroup: 6, family: 36 }, // 183
  { rank: -3, costBits: 0x41366666, limitGroup: 6, family: 36 }, // 184
  { rank: 1, costBits: 0x40ACCCCD, limitGroup: 7, family: 37 }, // 185
  { rank: 2, costBits: 0x41080000, limitGroup: 7, family: 37 }, // 186
  { rank: 3, costBits: 0x4139999A, limitGroup: 7, family: 37 }, // 187
  { rank: -1, costBits: 0x40866666, limitGroup: 7, family: 37 }, // 188
  { rank: -2, costBits: 0x40ECCCCD, limitGroup: 7, family: 37 }, // 189
  { rank: -3, costBits: 0x4129999A, limitGroup: 7, family: 37 }, // 190
  { rank: 1, costBits: 0x419A6666, limitGroup: 0, family: 38 }, // 191
  { rank: 1, costBits: 0x4099999A, limitGroup: -1, family: 39 }, // 192
  { rank: -1, costBits: 0x41000000, limitGroup: 4, family: 40 }, // 193
  { rank: -2, costBits: 0x41400000, limitGroup: 4, family: 40 }, // 194
  { rank: -3, costBits: 0x41800000, limitGroup: 4, family: 40 }, // 195
  { rank: 1, costBits: 0x4079999A, limitGroup: 4, family: 41 }, // 196
  { rank: 2, costBits: 0x40B33333, limitGroup: 4, family: 41 }, // 197
  { rank: 3, costBits: 0x40E9999A, limitGroup: 4, family: 41 }, // 198
  { rank: 4, costBits: 0x41100000, limitGroup: 4, family: 41 }, // 199
  { rank: 5, costBits: 0x412B3333, limitGroup: 4, family: 41 }, // 200
  { rank: 6, costBits: 0x41466666, limitGroup: 4, family: 41 }, // 201
  { rank: 1, costBits: 0x40600000, limitGroup: 4, family: 42 }, // 202
  { rank: 2, costBits: 0x40A80000, limitGroup: 4, family: 42 }, // 203
  { rank: 3, costBits: 0x40E00000, limitGroup: 4, family: 42 }, // 204
  { rank: 1, costBits: 0x40900000, limitGroup: 4, family: 43 }, // 205
  { rank: 2, costBits: 0x40E851EC, limitGroup: 4, family: 43 }, // 206
  { rank: 3, costBits: 0x412051EC, limitGroup: 4, family: 43 }, // 207
  { rank: 4, costBits: 0x414C7AE1, limitGroup: 4, family: 43 }, // 208
  { rank: 5, costBits: 0x4178A3D7, limitGroup: 4, family: 43 }, // 209
  { rank: 6, costBits: 0x41926666, limitGroup: 4, family: 43 }, // 210
  { rank: -1, costBits: 0x411B3333, limitGroup: 4, family: 43 }, // 211
  { rank: -2, costBits: 0x414EEEEF, limitGroup: 4, family: 43 }, // 212
  { rank: -3, costBits: 0x41815555, limitGroup: 4, family: 43 }, // 213
  { rank: -4, costBits: 0x419B3333, limitGroup: 4, family: 43 }, // 214
  { rank: 1, costBits: 0x40800000, limitGroup: -1, family: 44 }, // 215
  { rank: 2, costBits: 0x41000000, limitGroup: -1, family: 44 }, // 216
  { rank: 3, costBits: 0x41400000, limitGroup: -1, family: 44 }, // 217
  { rank: -1, costBits: 0x40400000, limitGroup: -1, family: 44 }, // 218
  { rank: -2, costBits: 0x40900000, limitGroup: -1, family: 44 }, // 219
  { rank: -3, costBits: 0x40C00000, limitGroup: -1, family: 44 }, // 220
];

export const WEAPON_NAMES: readonly string[] = [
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
