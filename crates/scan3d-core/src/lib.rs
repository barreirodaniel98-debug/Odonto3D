/// Tamaño máximo de un volumen, igual al abrir un DICOM, guardar un caso y reabrirlo.
/// Si estos límites difieren, un estudio grande se guarda pero después no se puede abrir.
pub const MAX_VOL_BYTES: usize = 1_610_612_736; // 1,5 GB
/// Máximo de vóxeles por eje (solo para descartar cabeceras absurdas).
pub const MAX_EJE: usize = 16_384;

pub mod archive;
pub mod diag;
pub mod dicom;
pub mod export_dicom;
pub mod firma;
pub mod vdc;

pub use archive::{detect_input_kind, load_input, load_input_with_progress, InputKind};
pub use diag::diagnose_input;
pub use dicom::{
    flip_volume, load_dicom_dir, load_dicom_dir_with_progress, LoadedStudy, PatientMeta, StudyMeta,
};
pub use export_dicom::{write_dicom_zip, ExportDicomResult};
pub use vdc::{
    desfiltrar, filtrar, read_oim, read_oim_with_progress, vol_sig, write_oim, CachedCompressed,
    LoadedOim, WriteOimResult,
};
