use crate::codec::compressed::source_model::cabac_contexts::{
    d_residual_default_weights, t_residual_default_weights, Contexts,
};
use crate::codec::CodecError;
use crate::DeltaT;
use arithmetic_coding::{decoder, encoder, fenwick};
use bitstream_io::{BigEndian, BitReader, BitWriter};
use std::io::Cursor;

// The field is chosen by the code that already knows what it is reading or writing.
#[derive(Copy, Clone)]
pub(crate) enum Field {
    Time,
    Decimation,
    Shift,
}

struct Models {
    time: fenwick::Order0,
    decimation: fenwick::Order0,
    shift: fenwick::Order0,
}

impl Models {
    fn select(&mut self, field: Field) -> &mut fenwick::Order0 {
        match field {
            Field::Time => &mut self.time,
            Field::Decimation => &mut self.decimation,
            Field::Shift => &mut self.shift,
        }
    }
}

pub(crate) struct Fields<S> {
    stream: S,
    models: Models,
    pub(crate) contexts: Contexts,
}

pub(crate) type EventWriter<'a> =
    Fields<encoder::Stream<u64, &'a mut BitWriter<Vec<u8>, BigEndian>>>;
pub(crate) type EventReader = Fields<decoder::Stream<u64, BitReader<Cursor<Vec<u8>>, BigEndian>>>;

const LIMIT: u64 = 1 << 30;
const PRECISION: u32 = 33;

impl<S> Fields<S> {
    fn new(stream: S, dt_ref: DeltaT) -> Self {
        let times = t_residual_default_weights(dt_ref);
        let contexts = Contexts {
            t_residual_max: (times.len() as i64 - 2) / 2,
        };
        let seeded =
            |counts: &[u64]| fenwick::Order0::from_counts(counts, LIMIT).expect("valid event counts");
        Self {
            stream,
            contexts,
            models: Models {
                time: seeded(&times),
                decimation: seeded(&d_residual_default_weights()),
                shift: seeded(&[1; 16]),
            },
        }
    }
}

impl<'a> EventWriter<'a> {
    pub(crate) fn writer(output: &'a mut BitWriter<Vec<u8>, BigEndian>, dt_ref: DeltaT) -> Self {
        Self::new(
            encoder::Stream::new(output, PRECISION).expect("valid precision"),
            dt_ref,
        )
    }

    pub(crate) fn write(
        &mut self,
        field: Field,
        symbols: impl IntoIterator<Item = usize>,
    ) -> Result<(), CodecError> {
        let mut bound = self
            .stream
            .with_model(self.models.select(field))
            .expect("fixed ADU precision");
        for symbol in symbols {
            bound.encode(Some(&symbol))?;
        }
        Ok(())
    }

    pub(crate) fn finish(mut self) -> Result<(), CodecError> {
        // The EOF distribution is used once and never shares counts with a field.
        let end = fenwick::Order0::from_counts(&[1], LIMIT).expect("valid end counts");
        self.stream
            .with_model(end)
            .expect("fixed ADU precision")
            .encode(None)?;
        // Each ADU has its own byte length. The reader supplies zeros at that boundary.
        self.stream.finish_with_implicit_zeros()?;
        Ok(())
    }
}

impl EventReader {
    pub(crate) fn reader(input: BitReader<Cursor<Vec<u8>>, BigEndian>, dt_ref: DeltaT) -> Self {
        Self::new(
            decoder::Stream::new(input, PRECISION).expect("valid precision"),
            dt_ref,
        )
    }

    pub(crate) fn read(&mut self, field: Field) -> usize {
        self.stream
            .with_model(self.models.select(field))
            .expect("fixed ADU precision")
            .decode()
            .expect("ADU read")
            .expect("expected a field")
    }
}
