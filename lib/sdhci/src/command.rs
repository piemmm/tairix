//! The commands a host issues: their response shapes and the command word
//! that encodes them. Each card protocol names its own commands over these.

use crate::regs;

/// How the controller returns a command's response.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ResponseKind {
    /// No response (`CMD0`).
    None,
    /// 48-bit response with CRC and index checking (R1, R5, R6, R7).
    Short,
    /// 48-bit response that carries neither a valid CRC nor the command
    /// index, so both checks are disabled (R3, R4: an operating-conditions
    /// register).
    ShortNoCrc,
    /// 48-bit response with a busy signal on the DAT line (R1b).
    ShortBusy,
    /// 136-bit response spanning `RESP0..RESP3` (R2: CID, CSD).
    Long,
}

impl ResponseKind {
    /// The command register's response-type-select bits, with the CRC and
    /// index checks the response shape carries.
    #[must_use]
    pub const fn cmd_flags(self) -> u32 {
        match self {
            ResponseKind::None => regs::RESP_NONE << regs::CMD_RESP_TYPE_SHIFT,
            // The 136-bit response echoes no command index.
            ResponseKind::Long => {
                (regs::RESP_136 << regs::CMD_RESP_TYPE_SHIFT) | regs::CMD_CRCCHK_EN
            }
            ResponseKind::Short => {
                (regs::RESP_48 << regs::CMD_RESP_TYPE_SHIFT)
                    | regs::CMD_CRCCHK_EN
                    | regs::CMD_IXCHK_EN
            }
            // Checking a response with no CRC flags a spurious CRC error.
            ResponseKind::ShortNoCrc => regs::RESP_48 << regs::CMD_RESP_TYPE_SHIFT,
            ResponseKind::ShortBusy => {
                (regs::RESP_48_BUSY << regs::CMD_RESP_TYPE_SHIFT)
                    | regs::CMD_CRCCHK_EN
                    | regs::CMD_IXCHK_EN
            }
        }
    }
}

/// One command the engine issues.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Command {
    /// 6-bit command index (`CMDn`).
    pub index: u8,
    /// Expected response shape.
    pub response: ResponseKind,
    /// The command moves data on the DAT lines; the transfer mode carries the
    /// direction.
    pub transfers_data: bool,
    /// The controller issues it as an abort, stopping the transfer in
    /// progress.
    pub aborts: bool,
}

impl Command {
    /// A command that moves no data.
    #[must_use]
    pub const fn new(index: u8, response: ResponseKind) -> Self {
        Self {
            index,
            response,
            transfers_data: false,
            aborts: false,
        }
    }

    /// A command that moves data.
    #[must_use]
    pub const fn data(index: u8, response: ResponseKind) -> Self {
        Self {
            index,
            response,
            transfers_data: true,
            aborts: false,
        }
    }

    /// The command register word (the upper half of `CMDTM`).
    #[must_use]
    pub const fn cmd_word(self) -> u32 {
        let mut word = ((self.index as u32) << regs::CMD_INDEX_SHIFT) | self.response.cmd_flags();
        if self.transfers_data {
            word |= regs::CMD_IS_DATA;
        }
        if self.aborts {
            word |= regs::CMD_TYPE_ABORT;
        }
        word
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_response_shape_checks_what_it_carries() {
        let short = ResponseKind::Short.cmd_flags();
        assert_eq!(short & regs::CMD_CRCCHK_EN, regs::CMD_CRCCHK_EN);
        assert_eq!(short & regs::CMD_IXCHK_EN, regs::CMD_IXCHK_EN);
        let ocr = ResponseKind::ShortNoCrc.cmd_flags();
        assert_eq!(ocr & (regs::CMD_CRCCHK_EN | regs::CMD_IXCHK_EN), 0);
        let long = ResponseKind::Long.cmd_flags();
        assert_eq!(long & regs::CMD_IXCHK_EN, 0, "R2 echoes no index");
        assert_eq!(ResponseKind::None.cmd_flags(), 0);
    }

    #[test]
    fn the_command_word_carries_the_index_data_and_abort() {
        let read = Command::data(53, ResponseKind::Short);
        assert_eq!(read.cmd_word() >> regs::CMD_INDEX_SHIFT, 53);
        assert_eq!(read.cmd_word() & regs::CMD_IS_DATA, regs::CMD_IS_DATA);
        let stop = Command {
            aborts: true,
            ..Command::new(12, ResponseKind::ShortBusy)
        };
        assert_eq!(stop.cmd_word() & regs::CMD_TYPE_ABORT, regs::CMD_TYPE_ABORT);
        assert_eq!(stop.cmd_word() & regs::CMD_IS_DATA, 0);
    }
}
