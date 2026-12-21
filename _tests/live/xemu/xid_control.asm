; Read complete 20-byte XID reports through the Xbox OHCI controller.
; Generated reset code transfers control to 0000:0700. LOG counts completed
; control transfers. DATA is the transfer destination written by OHCI DMA.
bits 16
org 0x700
cli
lgdt [gdt_ptr]
mov eax, cr0
or al, 1
mov cr0, eax
jmp dword 8:start
align 8
gdt: dq 0, 0x00cf9a000000ffff, 0x00cf92000000ffff
gdt_ptr: dw $ - gdt - 1
         dd gdt
bits 32
%define OHCI 0xfe000000
%define ED 0x3200
%define TD 0x3300
%define TAIL 0x3340
%define DATA 0x3400
%define SETUP 0x3440
%define LOG 0x5000
%macro pciwr 2
 mov dx,0xcf8
 mov eax,%1
 out dx,eax
 mov dx,0xcfc
 mov eax,%2
 out dx,eax
%endmacro
%macro control 6
 mov dword [ED], (64<<16) | %1
 mov dword [SETUP], %2 | (%3<<8) | (%4<<16)
 mov dword [SETUP+4], %5 | (%6<<16)
 mov ecx,%6
 call submit
 inc dword [LOG]
%endmacro
start:
 mov ax,16
 mov ds,ax
 mov es,ax
 mov ss,ax
 mov esp,0x6400
%ifdef PIT_WAIT
 ; Wake a parked CPU to inspect OHCI completion without busy-looping between USB frames.
 ; The generated protected-mode guest uses only the master PIC timer interrupt.
 mov edi,0x6600 + 0x30*8
 mov eax,irq0
 mov [edi],ax
 mov word [edi+2],8
 mov word [edi+4],0x8e00
 shr eax,16
 mov [edi+6],ax
 lidt [idt_pointer]
 mov al,0x11
 out 0x20,al
 out 0xa0,al
 mov al,0x30
 out 0x21,al
 mov al,0x38
 out 0xa1,al
 mov al,4
 out 0x21,al
 mov al,2
 out 0xa1,al
 mov al,1
 out 0x21,al
 out 0xa1,al
 mov al,0xff
 out 0xa1,al
 mov al,0xfe
 out 0x21,al
 mov al,0x34
 out 0x43,al
 mov ax,1193
 out 0x40,al
 mov al,ah
 out 0x40,al
 sti
%endif
 pciwr 0x80001010, OHCI
 pciwr 0x80001004, 6
 mov ebx,OHCI
 mov eax,[ebx]
 mov [LOG+4],eax
 mov eax,[ebx+0x54]
 mov [LOG+8],eax
 test al,1
 jnz .found
 ; Either PCI OHCI can own the first USB bus.
 pciwr 0x80001004, 0
 pciwr 0x80001810, OHCI
 pciwr 0x80001804, 6
 mov eax,[ebx+0x54]
 mov [LOG+8],eax
.found:
 mov dword [ebx+0x54],0x10
 mov dword [ebx+0x18],0x3000
 mov dword [ebx+0x04],0x90
 ; Address and configure the two hubs, then reset the port leading to the pad.
 control 0,0,5,1,0,0
 control 1,0,9,1,0,0
 control 1,0x23,3,4,3,0
 control 0,0,5,2,0,0
 control 2,0,9,1,0,0
 control 2,0x23,3,4,1,0
 control 0,0,5,3,0,0
 control 3,0,9,1,0,0
 ; GET_REPORT(Input, 0) on the direct gamepad.
again:
 control 3,0xa1,1,0x100,0,20
 mov eax,[DATA]
 mov [LOG+16],eax
 mov eax,[DATA+4]
 mov [LOG+20],eax
 jmp again
submit:
 ; The controller reads an ED and a linked setup, optional IN and status TD.
 mov dword [ED+4],TAIL
 mov dword [ED+8],TD
 mov dword [ED+12],0
 mov dword [TD],0xf2000000
 mov dword [TD+4],SETUP
 mov dword [TD+8],TD+16
 mov dword [TD+12],SETUP+7
 mov edi,TD+16
 test ecx,ecx
 jz .status_in
 mov dword [edi],0xf3100000
 mov dword [edi+4],DATA
 mov dword [edi+8],TD+32
 lea eax,[ecx+DATA-1]
 mov [edi+12],eax
 add edi,16
 mov eax,0xf3080000
 jmp .status
.status_in:
 mov eax,0xf3100000
.status:
 mov [edi],eax
 mov dword [edi+4],0
 mov dword [edi+8],TAIL
 mov dword [edi+12],0
 mov dword [ebx+0x20],ED
 mov dword [ebx+0x08],2
.poll:
%ifdef PIT_WAIT
 hlt
%endif
 mov eax,[ED+8]
 test al,1
 jnz fail
 and eax,0xfffffff0
 cmp eax,TAIL
 jne .poll
 ret
fail:
 mov eax,[TD]
 mov [LOG+24],eax
 mov eax,[TD+16]
 mov [LOG+28],eax
 hlt
 jmp fail

%ifdef PIT_WAIT
idt_pointer: dw 0x7ff
             dd 0x6600
irq0:
 push eax
 mov al,0x20
 out 0x20,al
 pop eax
 iretd
%endif
