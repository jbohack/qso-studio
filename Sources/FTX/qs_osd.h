// QSO Studio: ordered-statistics decoding of the FT8/FT4 LDPC code (see qs_osd.c).
#ifndef QS_OSD_H
#define QS_OSD_H

#include <stdint.h>
#include <ft8/message.h>

/// Use early LDPC estimates to select an information set, then check the
/// closest codeword against both its CRC and the original received bits.
int qs_osd_recover(const float* llr, int ft4, ftx_message_t* msg);

/// Targeted Deep retry. The 77-bit mask selects fixed payload bits in the input metrics.
int qs_osd_track(const float* llr, const uint8_t* mask, int ft4, ftx_message_t* msg);

/// Decodes 174 log-likelihoods (positive: bit 1) by OSD: order 1 over all 91 information bits,
/// order 2 over the `order2` least reliable. ap_mask (77 bits, may be NULL) marks AP-forced bits,
/// never flipped. On success writes the codeword (174 bits, 0/1), the hard errors among the
/// non-AP bits and the weighted distance, and returns 1. Only CRC-valid codewords are returned.
int qs_osd174(const float* llr, const uint8_t* ap_mask, int order2, uint8_t* cw, int* hard_errors, float* dmin);

#endif
