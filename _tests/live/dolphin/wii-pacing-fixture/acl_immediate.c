/* Leave the HCI interrupt-IN request unposted while retaining the ACL bulk-IN
 * request. The emulator decides whether each HID report can use it immediately. */
#include <gccore.h>
#include <ogc/usb.h>
#include <wiiuse/wpad.h>

volatile struct {
    u32 request_frames;
    u32 remaining;
    u32 deferred;
    u32 resubmitted;
    s32 rumble_result;
    s32 submit_result;
} acl_interrupt_hold;

static struct {
    s32 fd;
    u8 endpoint;
    u16 length;
    void *buffer;
    usbcallback callback;
    void *userdata;
} request;

s32 __real_USB_ReadIntrMsgAsync(s32, u8, u16, void *, usbcallback, void *);
s32 __real_WPAD_ScanPads(void);

s32 __wrap_USB_ReadIntrMsgAsync(s32 fd, u8 endpoint, u16 length, void *buffer,
                                usbcallback callback, void *userdata) {
    if (endpoint == 0x81 && acl_interrupt_hold.remaining && !acl_interrupt_hold.deferred) {
        request.fd = fd;
        request.endpoint = endpoint;
        request.length = length;
        request.buffer = buffer;
        request.callback = callback;
        request.userdata = userdata;
        acl_interrupt_hold.deferred = 1;
        return 0;
    }
    return __real_USB_ReadIntrMsgAsync(fd, endpoint, length, buffer, callback, userdata);
}

s32 __wrap_WPAD_ScanPads(void) {
    if (acl_interrupt_hold.request_frames) {
        acl_interrupt_hold.remaining = acl_interrupt_hold.request_frames;
        acl_interrupt_hold.request_frames = 0;
        /* One guest output produces an HCI Number Of Completed Packets event,
         * consuming the posted interrupt read. Post no further output during the hold. */
        acl_interrupt_hold.rumble_result = WPAD_Rumble(WPAD_CHAN_0, 1);
    } else if (acl_interrupt_hold.deferred && acl_interrupt_hold.remaining &&
               --acl_interrupt_hold.remaining == 0) {
        acl_interrupt_hold.deferred = 0;
        acl_interrupt_hold.submit_result =
            __real_USB_ReadIntrMsgAsync(request.fd, request.endpoint, request.length,
                                       request.buffer, request.callback, request.userdata);
        acl_interrupt_hold.resubmitted++;
        WPAD_Rumble(WPAD_CHAN_0, 0);
    }
    return __real_WPAD_ScanPads();
}
