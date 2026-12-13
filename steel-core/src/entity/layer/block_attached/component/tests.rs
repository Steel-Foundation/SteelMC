use steel_utils::BlockPos;

use super::BlockAttachment;

#[test]
fn survival_is_checked_on_the_tick_after_the_interval() {
    let attachment = BlockAttachment::new(BlockPos::new(0, 0, 0));
    for _ in 0..100 {
        assert!(!attachment.advance_check_timer());
    }
    assert!(attachment.advance_check_timer());
    assert!(!attachment.advance_check_timer());
}
