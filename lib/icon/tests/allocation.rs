//! A `!Boot`'s claims read under the heap's refusals: each refusal leaves the
//! claims unread, never passing for an application that claims less.

use tairix_fuzzseed::meter::{refused_at_each_or_whole, Metered};
use tairix_icon::riscos::{boot_claims, ClaimsUnread};

#[global_allocator]
static ALLOCATOR: Metered = Metered;

#[test]
fn a_refused_reading_leaves_the_claims_unread() {
    refused_at_each_or_whole(
        || {
            boot_claims(
                b"Set Edit$Dir <Obey$Dir>\n\
                  Set Alias$@RunType_FFF /<Edit$Dir>.!Run %%*0\n\
                  Set Alias$@RunType_FEB /<Edit$Dir>.!Run %%*0\n\
                  Set Font$Path <Edit$Dir>.\n",
            )
        },
        |unread: &ClaimsUnread| *unread == ClaimsUnread,
    );
}
