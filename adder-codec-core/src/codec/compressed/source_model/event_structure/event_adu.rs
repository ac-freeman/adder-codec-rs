use crate::codec::compressed::fenwick::facade::{EventReader, EventWriter, Field};
use crate::codec::compressed::source_model::event_structure::event_cube::EventCube;
use crate::codec::compressed::source_model::event_structure::BLOCK_SIZE;
use crate::codec::compressed::source_model::{ComponentCompression, HandleEvent};
use crate::codec::CodecError;
use crate::{AbsoluteT, DeltaT, Event, PlaneSize};

use bitstream_io::{BigEndian, BitReader, BitWrite, BitWriter};
use ndarray::Array2;
use nestify::nest;
use std::io::Cursor;
use std::mem::size_of;

nest! {
    #[derive(Clone, Debug, Default)]
    pub struct EventAdu {
        /// Contains the sparse events in the cube. The index is the relative interval of dt_ref from the start
        event_cubes: Array2<EventCube>,

        /// The absolute time of the Adu's beginning (not necessarily aligned to an event. We structure
        /// cubes to be in temporal lockstep at the beginning.)
        pub(crate) start_t: AbsoluteT,

        /// How many ticks each input interval spans
        pub(crate) dt_ref: DeltaT,

        /// How many dt_ref intervals the whole adu spans
        pub(crate) num_intervals: usize,

        pub(crate) skip_adu: bool,

        cube_to_write_count: u16,

        pub(crate) state:
            #[derive(Clone, Debug, Default, PartialEq)]
            pub enum AduState {
                Compressed,
                Decompressed,
                #[default]
                Empty,
            },

        first_run: bool,

        decompress_block_idx: (usize, usize), // decompressed_event_queue: VecDeque<Event>,
    }
}

impl EventAdu {
    pub(crate) fn new(
        plane: PlaneSize,
        start_t: AbsoluteT,
        dt_ref: DeltaT,
        num_intervals: usize,
    ) -> Self {
        let blocks_y = plane.h_usize().div_ceil(BLOCK_SIZE);
        let blocks_x = plane.w_usize().div_ceil(BLOCK_SIZE);

        Self {
            event_cubes: Array2::from_shape_fn((blocks_y, blocks_x), |(y, x)| {
                EventCube::new(
                    y as u16 * BLOCK_SIZE as u16,
                    x as u16 * BLOCK_SIZE as u16,
                    plane.c_usize(),
                    start_t,
                    dt_ref,
                    num_intervals,
                )
            }),
            start_t,
            dt_ref,
            num_intervals,
            skip_adu: true,
            cube_to_write_count: 0,
            // decompressed_event_queue: VecDeque::with_capacity(plane.volume() * 4),
            state: Default::default(),
            first_run: true,
            decompress_block_idx: (0, 0),
        }
    }

    pub fn compress(
        &mut self,
        stream: &mut BitWriter<Vec<u8>, BigEndian>,
        c_thresh_max: u8,
    ) -> Result<(), CodecError> {
        let mut encoder = EventWriter::writer(&mut *stream, self.dt_ref);

        // Write out the starting timestamp of the Adu
        encoder.write(Field::Time, self.start_t.to_be_bytes().map(usize::from))?;

        for cube in self.event_cubes.iter_mut() {
            debug_assert_eq!(cube.start_t, self.start_t);
            cube.compress_intra(&mut encoder, Some(c_thresh_max))?;
        }

        for cube in self.event_cubes.iter_mut() {
            debug_assert_eq!(cube.start_t, self.start_t);
            cube.compress_inter(&mut encoder, Some(c_thresh_max))?;
        }

        encoder.finish()?;
        stream.byte_align()?;
        stream.flush()?;

        self.clear_compression();

        Ok(())
    }

    pub fn decompress(&mut self, stream: BitReader<Cursor<Vec<u8>>, BigEndian>) {
        self.clear_decompression();

        // let mut adu = Self::new(plane, start_t, dt_ref, num_intervals);

        let mut decoder = EventReader::reader(stream, self.dt_ref);

        // Read the starting timestamp of the Adu
        let mut start_t = [0u8; size_of::<AbsoluteT>()];

        for byte in start_t.iter_mut() {
            *byte = decoder.read(Field::Time) as u8;
        }

        for block_idx_y in 0..self.event_cubes.nrows() {
            for block_idx_x in 0..self.event_cubes.ncols() {
                self.event_cubes[[block_idx_y, block_idx_x]]
                    .decompress_intra(&mut decoder, self.start_t);
                debug_assert_eq!(
                    self.event_cubes[[block_idx_y, block_idx_x]].start_t,
                    self.start_t
                );
            }
        }

        for block_idx_y in 0..self.event_cubes.nrows() {
            for block_idx_x in 0..self.event_cubes.ncols() {
                self.event_cubes[[block_idx_y, block_idx_x]].decompress_inter(&mut decoder);
                debug_assert_eq!(
                    self.event_cubes[[block_idx_y, block_idx_x]].start_t,
                    self.start_t
                );
            }
        }
        self.state = AduState::Decompressed;
        self.first_run = false;
    }

    pub fn decoder_is_empty(&self) -> bool {
        self.state == AduState::Empty
    }
}

impl HandleEvent for EventAdu {
    /// Take in a raw event and place it at the appropriate location.
    ///
    /// Assume that the event does fit within the adu's time frame. This is checked at the caller.
    ///
    /// Returns true if this is the first event that the Adu has ingested
    fn ingest_event(&mut self, event: Event) -> bool {
        let idx_y = event.coord.y_usize() / BLOCK_SIZE;
        let idx_x = event.coord.x_usize() / BLOCK_SIZE;

        if self.event_cubes[[idx_y, idx_x]].ingest_event(event) {
            self.cube_to_write_count += 1;
        };

        if self.skip_adu {
            self.skip_adu = false;
            true
        } else {
            false
        }
    }

    fn digest_event(&mut self) -> Result<Event, CodecError> {
        let (a, b) = self.decompress_block_idx;
        match self.event_cubes[[a, b]].digest_event() {
            Err(CodecError::NoMoreEvents) => {
                if a == self.event_cubes.shape()[0] - 1 && b == self.event_cubes.shape()[1] - 1 {
                    self.state = AduState::Empty;
                    return Err(CodecError::NoMoreEvents);
                } else if b == self.event_cubes.shape()[1] - 1 {
                    self.decompress_block_idx = (a + 1, 0);
                } else {
                    self.decompress_block_idx = (a, b + 1);
                }

                // Call it recursively on the new block idx
                self.digest_event()
            }
            Ok(event) => Ok(event),
            Err(e) => Err(e),
        }
    }

    fn clear_compression(&mut self) {
        for cube in self.event_cubes.iter_mut() {
            cube.clear_compression();
        }
        self.skip_adu = true;
        self.cube_to_write_count = 0;
        self.start_t += self.num_intervals as AbsoluteT * self.dt_ref;
        self.state = AduState::Empty;
    }

    fn clear_decompression(&mut self) {
        if !(self.first_run) {
            // Only do this reset if we're not at the very beginning of the stream
            for cube in self.event_cubes.iter_mut() {
                cube.clear_compression();
            }
            self.skip_adu = true;
            self.cube_to_write_count = 0;
            self.start_t += self.num_intervals as AbsoluteT * self.dt_ref;
            self.decompress_block_idx = (0, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::codec::compressed::fenwick::facade::{EventWriter, Field};
    use crate::codec::compressed::source_model::event_structure::event_adu::EventAdu;
    use crate::codec::compressed::source_model::{ComponentCompression, HandleEvent};
    use crate::codec::CodecError;
    use crate::{Coord, Event, PlaneSize};

    use bitstream_io::{BigEndian, BitReader, BitWrite, BitWriter};
    use std::cmp::min;
    use std::io::Cursor;

    #[test]
    fn build_adu() -> Result<(), Box<dyn std::error::Error>> {
        let plane = PlaneSize::new(100, 100, 3)?;
        let start_t = 0;
        let dt_ref = 255;
        let num_intervals = 10;

        let adu = EventAdu::new(plane, start_t, dt_ref, num_intervals);

        assert_eq!(adu.event_cubes.shape(), &[7, 7]);

        Ok(())
    }

    /// Create an Adu that's 2 cubes tall, 1 cube wide
    #[test]
    fn build_tiny_adu() -> Result<(), Box<dyn std::error::Error>> {
        let plane = PlaneSize::new(16, 30, 1)?;
        let start_t = 0;
        let dt_ref = 255;
        let num_intervals = 10;

        let adu = EventAdu::new(plane, start_t, dt_ref, num_intervals);

        assert_eq!(adu.event_cubes.shape(), &[2, 1]);

        Ok(())
    }

    #[test]
    fn compress_tiny_adu_intra() -> Result<(), Box<dyn std::error::Error>> {
        let plane = PlaneSize::new(16, 30, 1)?;
        let start_t = 0;
        let dt_ref = 255;
        let num_intervals = 10;

        let mut adu = EventAdu::new(plane, start_t, dt_ref, num_intervals);

        assert_eq!(adu.event_cubes.shape(), &[2, 1]);

        let mut counter = 0;
        for y in 0..30 {
            for x in 0..16 {
                adu.ingest_event(Event {
                    coord: Coord { x, y, c: None },
                    t: min(280 + counter, start_t + dt_ref * num_intervals as u32),
                    d: 7,
                });
                if 280 + counter > start_t + dt_ref * num_intervals as u32 {
                    break;
                } else {
                    counter += 1;
                }
            }
        }

        let bufwriter = Vec::new();
        let mut stream = BitWriter::endian(bufwriter, BigEndian);

        compress_test(&mut adu, &mut stream, 0)?;

        let stream = BitReader::endian(Cursor::new(stream.into_writer()), BigEndian);
        let mut adu2 = EventAdu::new(plane, start_t, dt_ref, num_intervals);
        adu2.decompress(stream);

        assert_eq!(adu.event_cubes.shape(), adu2.event_cubes.shape());
        for (cube1, cube2) in adu.event_cubes.iter().zip(adu2.event_cubes.iter()) {
            for (block1, block2) in cube1
                .raw_event_lists
                .iter()
                .zip(cube2.raw_event_lists.iter())
            {
                assert_eq!(block1.len(), block2.len());
                for (row1, row2) in block1.iter().zip(block2.iter()) {
                    for (px1, px2) in row1.iter().zip(row2.iter()) {
                        if !px1.is_empty() {
                            for (elem1, elem2) in px1.iter().zip(px2.iter()) {
                                assert!(elem1.t == elem2.t || px2.is_empty());
                            }
                        } else {
                            assert!(px1 == px2 || px2.is_empty());
                        }
                    }
                }
            }
        }

        Ok(())
    }

    fn compress_test(
        adu: &mut EventAdu,
        stream: &mut BitWriter<Vec<u8>, BigEndian>,
        c_thresh_max: u8,
    ) -> Result<(), CodecError> {
        let mut encoder = EventWriter::writer(&mut *stream, adu.dt_ref);

        // Write out the starting timestamp of the Adu
        encoder.write(Field::Time, adu.start_t.to_be_bytes().map(usize::from))?;

        for cube in adu.event_cubes.iter_mut() {
            debug_assert_eq!(cube.start_t, adu.start_t);
            cube.compress_intra(&mut encoder, Some(c_thresh_max))?;
        }

        for cube in adu.event_cubes.iter_mut() {
            debug_assert_eq!(cube.start_t, adu.start_t);
            cube.compress_inter(&mut encoder, Some(c_thresh_max))?;
        }

        encoder.finish()?;
        stream.byte_align()?;
        stream.flush()?;

        Ok(())
    }

    #[test]
    fn compress_tiny_adu_inter() -> Result<(), Box<dyn std::error::Error>> {
        let plane = PlaneSize::new(16, 30, 1)?;
        let start_t = 0;
        let dt_ref = 255;
        let num_intervals = 10;

        let mut adu = EventAdu::new(plane, start_t, dt_ref, num_intervals);

        assert_eq!(adu.event_cubes.shape(), &[2, 1]);

        let mut counter = 0;
        for y in 0..30 {
            for x in 0..16 {
                for _ in 0..3 {
                    let event = Event {
                        coord: Coord { x, y, c: None },
                        t: min(280 + counter, start_t + dt_ref * num_intervals as u32),
                        d: 7,
                    };
                    counter += 1;
                    if counter == 233 {
                        dbg!(event);
                    }
                    adu.ingest_event(event);

                    if 28 + counter > start_t + dt_ref * num_intervals as u32 {
                        break;
                    }
                }
            }
        }

        let bufwriter = Vec::new();
        let mut stream = BitWriter::endian(bufwriter, BigEndian);

        compress_test(&mut adu, &mut stream, 0)?;

        let encoded_data = stream.into_writer();
        let stream = BitReader::endian(Cursor::new(encoded_data.clone()), BigEndian);
        let mut adu2 = EventAdu::new(plane, start_t, dt_ref, num_intervals);
        adu2.decompress(stream);

        assert_eq!(adu.event_cubes.shape(), adu2.event_cubes.shape());
        let mut pixel_count = 0;
        for (cube1, cube2) in adu.event_cubes.iter().zip(adu2.event_cubes.iter()) {
            for (block1, block2) in cube1
                .raw_event_lists
                .iter()
                .zip(cube2.raw_event_lists.iter())
            {
                assert_eq!(block1.len(), block2.len());
                for (row1, row2) in block1.iter().zip(block2.iter()) {
                    for (px1, px2) in row1.iter().zip(row2.iter()) {
                        if !px1.is_empty() {
                            for (elem1, elem2) in px1.iter().zip(px2.iter()) {
                                pixel_count += 1;
                                assert!(elem1.t == elem2.t || px2.is_empty());
                            }
                        } else {
                            assert!(px1 == px2 || px2.is_empty());
                        }
                    }
                }
            }
        }

        dbg!(encoded_data.len());
        dbg!(pixel_count * 9);
        assert!(encoded_data.len() < pixel_count * 9);

        Ok(())
    }

    // A fresh decoder checks every pixel, including empty and padded slots.
    #[test]
    fn round_trip_padded_event_grids() -> Result<(), Box<dyn std::error::Error>> {
        for (width, height) in [(1, 1), (16, 16), (17, 16), (31, 33), (48, 32), (33, 17)] {
            for channels in [1, 3] {
                let plane = PlaneSize::new(width, height, channels)?;
                for mode in 0..8u32 {
                    let start = 0x01020304 + mode;
                    let mut input = EventAdu::new(plane, start, 255, 64);
                    for y in 0..height {
                        for x in 0..width {
                            for c in 0..channels {
                                let i = (u32::from(y) * u32::from(width) + u32::from(x))
                                    * u32::from(channels)
                                    + u32::from(c);
                                let count = match mode {
                                    0 => 0,
                                    1 => u32::from(i == 0),
                                    2 => {
                                        if x + 1 == width && y + 1 == height && c + 1 == channels {
                                            3
                                        } else {
                                            0
                                        }
                                    }
                                    3 => 1,
                                    4 => {
                                        if i % 17 == 0 {
                                            2
                                        } else {
                                            0
                                        }
                                    }
                                    5 => {
                                        if (x / 16 + y / 16) % 2 == 0 {
                                            3
                                        } else {
                                            0
                                        }
                                    }
                                    6 => (i * 73 + 13) % 5,
                                    _ => 3,
                                };
                                for j in 0..count {
                                    input.ingest_event(Event {
                                        coord: Coord {
                                            x,
                                            y,
                                            c: (channels > 1).then_some(c),
                                        },
                                        t: start
                                            + 1
                                            + i % 241
                                            + j * if mode == 7 { 4001 } else { 63 },
                                        d: (4 + (i + j) % 5) as u8,
                                    });
                                }
                            }
                        }
                    }
                    let mut writer = BitWriter::endian(Vec::new(), BigEndian);
                    input.clone().compress(&mut writer, 0)?;
                    let bytes = writer.into_writer();
                    let mut output = EventAdu::new(plane, start, 255, 64);
                    output.decompress(BitReader::endian(Cursor::new(bytes), BigEndian));
                    for (a, b) in input.event_cubes.iter().zip(output.event_cubes.iter()) {
                        for (block, other) in a.raw_event_lists.iter().zip(&b.raw_event_lists) {
                            for (row, decoded) in block.iter().zip(other) {
                                for (pixel, result) in row.iter().zip(decoded) {
                                    assert_eq!(
                                        pixel, result,
                                        "{width}x{height}x{channels}, mode {mode}"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
