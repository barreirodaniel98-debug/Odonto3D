pub mod archive;
pub mod dicom;
pub mod export_dicom;
pub mod vdc;

pub use archive::{detect_input_kind, load_input, InputKind};
pub use dicom::{load_dicom_dir, LoadedStudy, PatientMeta, StudyMeta};
pub use export_dicom::{write_dicom_zip, ExportDicomResult};
pub use vdc::{
    desfiltrar, filtrar, read_oim, vol_sig, write_oim, CachedCompressed, LoadedOim, WriteOimResult,
};
