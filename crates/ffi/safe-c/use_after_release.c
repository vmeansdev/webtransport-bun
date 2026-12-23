/* Must not pass: the buffer is read after its release. */
#include "webtransport.h"

size_t size(wt_session session);
size_t size(wt_session session) {
    wt_buf *WT_OWNED WT_NULLABLE buf = wt_session_try_read_datagrams(session, 1, NULL);
    wt_buf_release(buf);
    return wt_buf_size(buf);
}
