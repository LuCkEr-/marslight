// The real RTP queue gets packet buffers and reports to these host callbacks.
// No socket, live host or decoder is required. Run tests/linux-rtp-video.sh.
#include "Limelight-internal.h"
// Platform.h defines NDEBUG outside LC_DEBUG, which forces synthetic drops.
#undef NDEBUG
#include <assert.h>
#include <rs.h>

enum { SIZE = 64 + MAX_RTP_HEADER_SIZE, DATA = 4, PARITY = 2, TOTAL = DATA + PARITY };
int AppVersionQuad[4] = {7, 1, 431, -1};
STREAM_CONFIGURATION StreamConfig = {.packetSize = SIZE - MAX_RTP_HEADER_SIZE};
CONNECTION_LISTENER_CALLBACKS ListenerCallbacks;
static unsigned delivered;
uint64_t PltGetMicroseconds(void) { return 10000; }
bool isReferenceFrameInvalidationEnabled(void) { return true; }
void connectionSawFrame(uint32_t frame) {}
void connectionSendFrameFecStatus(PSS_FRAME_FEC_STATUS status) {}
void notifyFrameLost(unsigned frame, bool speculative) {}
void queueRtpPacket(PRTPV_QUEUE_ENTRY entry) {
    delivered++;
    free(entry->packet);
}

// Generate parity over complete data packets, then set the on-wire headers
// including the FEC indices, as on Sunshine.
static void block(PRTP_VIDEO_QUEUE queue, unsigned frame, unsigned selected) {
    uint8_t* packets[TOTAL];
    for (unsigned i = 0; i < TOTAL; ++i) {
        packets[i] = calloc(1, SIZE + sizeof(RTPV_QUEUE_ENTRY));
        assert(packets[i]);
    }
    for (unsigned i = 0; i < TOTAL; ++i) {
        if (i == DATA) {
            reed_solomon* rs = reed_solomon_new(DATA, PARITY);
            assert(rs);
            assert(reed_solomon_encode(rs, packets, TOTAL, SIZE) == 0);
            reed_solomon_release(rs);
        }
        PRTP_PACKET rtp = (PRTP_PACKET)packets[i];
        rtp->header = FLAG_EXTENSION;
        rtp->sequenceNumber = frame * TOTAL + i;
        PNV_VIDEO_PACKET video = (PNV_VIDEO_PACKET)(packets[i] + MAX_RTP_HEADER_SIZE);
        video->frameIndex = LE32(frame);
        video->fecInfo = LE32((DATA << 22) | (i << 12) | (50 << 4));
        video->multiFecBlocks = 0;
        if (i < DATA) {
            video->flags = FLAG_CONTAINS_PIC_DATA | (i == 0 ? FLAG_SOF : 0) |
                           (i == DATA - 1 ? FLAG_EOF : 0);
        }
    }

    for (unsigned i = 0; i < TOTAL; ++i) {
        if (selected & (1u << i)) {
            int result = RtpvAddPacket(queue, (PRTP_PACKET)packets[i], SIZE,
                                       (PRTPV_QUEUE_ENTRY)(packets[i] + SIZE));
            assert(result == RTPF_RET_QUEUED);
        } else {
            free(packets[i]);
        }
    }
}

int main(void) {
    RTP_VIDEO_QUEUE queue, other;
    RTP_VIDEO_STATS stats;
    RtpvInitializeQueue(&queue);
    RtpvInitializeQueue(&other);
    block(&queue, 1, 0x0f); // intact, no parity received
    block(&queue, 2, 0x39); // data 0 and 3, both parity packets
    RtpvGetStats(&queue, &stats);
    assert(delivered == 8);
    assert(stats.packetCountFecRecovered == 2);
    assert(stats.packetCountFecFailed == 0);
    block(&queue, 3, 0x18); // just one data packet plus one parity
    RtpvGetStats(&queue, &stats);
    assert(stats.packetCountFecFailed == 0); // speculative loss isn't final
    block(&queue, 4, 0x0f);
    block(&queue, 6, 0x0f); // no observed packet count for frame 5
    RtpvGetStats(&queue, &stats);
    assert(delivered == 16);
    assert(stats.packetCountVideo == 5 * DATA);
    assert(stats.packetCountFecRecovered == 2);
    assert(stats.packetCountFecFailed == 3);
    RtpvGetStats(&other, &stats);
    assert(stats.packetCountFecRecovered == 0 && stats.packetCountFecFailed == 0);
    RtpvCleanupQueue(&queue);
    RtpvCleanupQueue(&other);
}
