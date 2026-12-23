/* Must not pass: the buffer is never released. */
#include "webtransport.h"

size_t size(wt_session session);
size_t size(wt_session session) {
    wt_buf *WT_OWNED WT_NULLABLE buf = wt_session_try_read_datagrams(session, 1, NULL);
    return wt_buf_size(buf);
}
