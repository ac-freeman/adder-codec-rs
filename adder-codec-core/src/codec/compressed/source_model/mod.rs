use crate::codec::compressed::fenwick::facade::{EventReader, EventWriter};
use crate::codec::CodecError;
use crate::{AbsoluteT, Event};

pub trait HandleEvent {
    fn ingest_event(&mut self, event: Event) -> bool;

    fn digest_event(&mut self) -> Result<Event, CodecError>;
    /// Clear out the cube's events and increment the start time by the cube's duration
    fn clear_compression(&mut self);
    fn clear_decompression(&mut self);
}

trait ComponentCompression {
    fn compress_intra(
        &mut self,
        encoder: &mut EventWriter<'_>,
        threshold_option: Option<u8>,
    ) -> Result<(), CodecError>;
    fn decompress_intra(&mut self, decoder: &mut EventReader, start_t: AbsoluteT);
    fn decompress_inter(&mut self, decoder: &mut EventReader);
    fn compress_inter(
        &mut self,
        encoder: &mut EventWriter<'_>,
        c_thresh_max: Option<u8>,
    ) -> Result<(), CodecError>;
}
pub mod cabac_contexts;
pub mod event_structure;

// fn predict_t_from_d_residual(reference_t: AbsoluteT, d_residual: i16, dt_ref: DeltaT) -> AbsoluteT {
//     reference_t + d_residual as DeltaT * dt_ref
// }
