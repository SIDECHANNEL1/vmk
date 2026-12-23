MEMORY
{
  /* Cornix LP (Ebyte E73-2G4M08S1C nRF52840) with nrfmicro / Adafruit nRF52 UF2 bootloader
   * (reclaims any 0x00001000..0x00027000 SoftDevice region directly from 0x00001000).
   * Upper bound stays below StorageConfig::start_addr (0xD4000..0xF4000, 128 KiB) and
   * boot_partition (0xF4000..0x100000, 48 KiB).
   * WARNING: Flashing at 0x00001000 overwrites any pre-flashed S140 SoftDevice; returning to a
   * SoftDevice-linked firmware requires restoring the backed-up CURRENT.UF2 image. */
  FLASH : ORIGIN = 0x00001000, LENGTH = 0xC3000
  RAM : ORIGIN = 0x20000008, LENGTH = 255K
}
