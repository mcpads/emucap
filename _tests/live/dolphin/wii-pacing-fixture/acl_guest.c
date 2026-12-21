/* Test guest. Inspect the actual libogc IOS buffer before the Bluetooth stack
 * recycles it. An optional bounded delay leaves the next bulk-IN unsubmitted. */
#include <gccore.h>
#include <ogc/usb.h>
#include <string.h>

#define SLOTS 64
#define BYTES 32

struct acl_record {
    u32 address;
    u32 length;
    u8 packet[BYTES];
};

volatile struct {
    u32 count;
    u32 hold_fields;
    u32 deferred;
    u32 errors;
    struct acl_record records[SLOTS];
} acl_observation;

struct read_request {
    s32 fd;
    u8 endpoint;
    u16 length;
    void *buffer;
    usbcallback callback;
    void *userdata;
};

static struct read_request pending;
s32 __real_USB_ReadBlkMsgAsync(s32, u8, u16, void *, usbcallback, void *);
void __real_VIDEO_WaitVSync(void);

static s32 completed(s32 n, void *unused) {
    (void)unused;
    const struct read_request r = pending;
    const u8 *p = r.buffer;
    if (n >= 12 && n <= BYTES && p[8] == 0xa1 && p[9] >= 0x30 &&
        (p[9] <= 0x37 || p[9] == 0x3e || p[9] == 0x3f)) {
        volatile struct acl_record *out = &acl_observation.records[acl_observation.count % SLOTS];
        out->address = MEM_VIRTUAL_TO_PHYSICAL(p);
        out->length = (u32)n;
        for (s32 i=0; i<n; i++) out->packet[i]=p[i];
        acl_observation.count++;
    }
    return r.callback(n,r.userdata);
}

static s32 submit(void) {
    return __real_USB_ReadBlkMsgAsync(pending.fd,pending.endpoint,pending.length,
                                      pending.buffer,completed,NULL);
}

s32 __wrap_USB_ReadBlkMsgAsync(s32 fd, u8 endpoint, u16 length, void *buffer,
                               usbcallback callback, void *userdata) {
    /* libbte posts one Bluetooth bulk-IN and reposts from its completion. */
    if (endpoint != 0x82 || !callback)
        return __real_USB_ReadBlkMsgAsync(fd,endpoint,length,buffer,callback,userdata);
    if (acl_observation.deferred) {
        acl_observation.errors++;
        return -1;
    }
    pending = (struct read_request){fd,endpoint,length,buffer,callback,userdata};
    if (acl_observation.hold_fields) {
        acl_observation.deferred=1;
        return 0;
    }
    return submit();
}

void __wrap_VIDEO_WaitVSync(void) {
    __real_VIDEO_WaitVSync();
    if (acl_observation.deferred && acl_observation.hold_fields &&
        --acl_observation.hold_fields == 0) {
        acl_observation.deferred = 0;
        if (submit()<0) acl_observation.errors++;
    }
}
