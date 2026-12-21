.syntax unified
.cpu arm7tdmi
.section .text
.arm
b entry
.org 0xc0
entry:
 ldr r4, =0x02000100
 ldr r5, =0x02040100
 ldr r6, =0xe12fff1e
 str r6,[r4]
 mov lr,pc
 bx r4
 str r6,[r5]
 mov lr,pc
 bx r5
 @ Write MOV r0,#7 over a previously serviced BX LR.
 ldr r1, =0xe5856000
 str r1,[r4,#-4]
 str r6,[r4,#4]
 ldr r6, =0xe3a00007
 sub r7,r4,#4
 mov lr,pc
 bx r7
 mov lr,pc
 bx r4
 ldr r1, =0x03000100
 str r0,[r1]
 ldr r7, =0x08000201
 bx r7
.ltorg
.org 0x200
.thumb
 ldr r1, =0x4770202a
 str r1,[r4]
 lsrs r1,r1,#16
 strh r1,[r5,#2]
 adds r7,r4,#1
 bl thumb_call
 ldr r1, =0x03000100
 str r0,[r1,#4]
 ldr r7, =0x08000240
 bx r7
thumb_call:
 bx r7
.ltorg
.org 0x240
.arm
 ldr r1, =0x040000d4
 ldr r2, =0x08000380
 str r2,[r1]
 str r5,[r1,#4]
 ldr r2, =0x84000001
 str r2,[r1,#8]
 mov lr,pc
 bx r4
 b save
.ltorg
.org 0x300
save:
 mov lr,pc
 bx r4
 b done
.org 0x340
#ifdef ARCHIVE
done: b archive
#else
done: b done
#endif
.org 0x380
.word 0xe12fff1e

#ifdef ARCHIVE
.org 0x400
archive:
 @ Replace one lane of an ARM instruction via the EWRAM mirror.
 ldr r3, =0xe3a0002a
 str r3,[r4,#0x20]
 mov r2,#7
 strb r2,[r5,#0x20]
 ldr r6, =0xe12fff1e
 str r6,[r4,#0x24]
 add r7,r4,#0x20
 mov lr,pc
 bx r7
 ldr r1, =0x03000100
 str r0,[r1,#8]
 @ Leave the first cross-frame dispatch inside the 128-example report.
 .rept 216
 nop
 .endr
 @ Keep executing a single word across recording boundaries.
 ldr r6, =0xeafffffe
 str r6,[r4]
 bx r4
.ltorg
#endif
