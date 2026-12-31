// Four possible material decisions require two bits per block.
pub(crate) const BITS_PER_DECISION: usize = 2;
pub(crate) const MATERIAL_ORE_CELL_HEIGHT: usize = u16::BITS as usize / BITS_PER_DECISION;
