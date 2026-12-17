import logging
import sys
import unittest

from units import convert

logging.basicConfig(stream=sys.stderr, level=logging.INFO, format="%(asctime)s %(name)s %(levelname)s %(message)s")


class Conversions(unittest.TestCase):
    def test_001_km_to_m(self):
        self.assertAlmostEqual(convert(1, 'km', 'm'), 1000.0)

    def test_002_m_to_km(self):
        self.assertAlmostEqual(convert(1000.0, 'm', 'km'), 1)

    def test_003_km_to_m(self):
        self.assertAlmostEqual(convert(2.5, 'km', 'm'), 2500.0)

    def test_004_m_to_km(self):
        self.assertAlmostEqual(convert(2500.0, 'm', 'km'), 2.5)

    def test_005_km_to_m(self):
        self.assertAlmostEqual(convert(10, 'km', 'm'), 10000.0)

    def test_006_m_to_km(self):
        self.assertAlmostEqual(convert(10000.0, 'm', 'km'), 10)

    def test_007_km_to_m(self):
        self.assertAlmostEqual(convert(42, 'km', 'm'), 42000.0)

    def test_008_m_to_km(self):
        self.assertAlmostEqual(convert(42000.0, 'm', 'km'), 42)

    def test_009_km_to_m(self):
        self.assertAlmostEqual(convert(100, 'km', 'm'), 100000.0)

    def test_010_m_to_km(self):
        self.assertAlmostEqual(convert(100000.0, 'm', 'km'), 100)

    def test_011_km_to_m(self):
        self.assertAlmostEqual(convert(0.3, 'km', 'm'), 300.0)

    def test_012_m_to_km(self):
        self.assertAlmostEqual(convert(300.0, 'm', 'km'), 0.3)

    def test_013_km_to_m(self):
        self.assertAlmostEqual(convert(7, 'km', 'm'), 7000.0)

    def test_014_m_to_km(self):
        self.assertAlmostEqual(convert(7000.0, 'm', 'km'), 7)

    def test_015_km_to_m(self):
        self.assertAlmostEqual(convert(12.75, 'km', 'm'), 12750.0)

    def test_016_m_to_km(self):
        self.assertAlmostEqual(convert(12750.0, 'm', 'km'), 12.75)

    def test_017_km_to_m(self):
        self.assertAlmostEqual(convert(3, 'km', 'm'), 3000.0)

    def test_018_m_to_km(self):
        self.assertAlmostEqual(convert(3000.0, 'm', 'km'), 3)

    def test_019_km_to_m(self):
        self.assertAlmostEqual(convert(1000, 'km', 'm'), 1000000.0)

    def test_020_m_to_km(self):
        self.assertAlmostEqual(convert(1000000.0, 'm', 'km'), 1000)

    def test_021_km_to_m(self):
        self.assertAlmostEqual(convert(0.01, 'km', 'm'), 10.0)

    def test_022_m_to_km(self):
        self.assertAlmostEqual(convert(10.0, 'm', 'km'), 0.01)

    def test_023_km_to_m(self):
        self.assertAlmostEqual(convert(250, 'km', 'm'), 250000.0)

    def test_024_m_to_km(self):
        self.assertAlmostEqual(convert(250000.0, 'm', 'km'), 250)

    def test_025_m_to_cm(self):
        self.assertAlmostEqual(convert(1, 'm', 'cm'), 100.0)

    def test_026_cm_to_m(self):
        self.assertAlmostEqual(convert(100.0, 'cm', 'm'), 1)

    def test_027_m_to_cm(self):
        self.assertAlmostEqual(convert(2.5, 'm', 'cm'), 250.0)

    def test_028_cm_to_m(self):
        self.assertAlmostEqual(convert(250.0, 'cm', 'm'), 2.5)

    def test_029_m_to_cm(self):
        self.assertAlmostEqual(convert(10, 'm', 'cm'), 1000.0)

    def test_030_cm_to_m(self):
        self.assertAlmostEqual(convert(1000.0, 'cm', 'm'), 10)

    def test_031_m_to_cm(self):
        self.assertAlmostEqual(convert(42, 'm', 'cm'), 4200.0)

    def test_032_cm_to_m(self):
        self.assertAlmostEqual(convert(4200.0, 'cm', 'm'), 42)

    def test_033_m_to_cm(self):
        self.assertAlmostEqual(convert(100, 'm', 'cm'), 10000.0)

    def test_034_cm_to_m(self):
        self.assertAlmostEqual(convert(10000.0, 'cm', 'm'), 100)

    def test_035_m_to_cm(self):
        self.assertAlmostEqual(convert(0.3, 'm', 'cm'), 30.0)

    def test_036_cm_to_m(self):
        self.assertAlmostEqual(convert(30.0, 'cm', 'm'), 0.3)

    def test_037_m_to_cm(self):
        self.assertAlmostEqual(convert(7, 'm', 'cm'), 700.0)

    def test_038_cm_to_m(self):
        self.assertAlmostEqual(convert(700.0, 'cm', 'm'), 7)

    def test_039_m_to_cm(self):
        self.assertAlmostEqual(convert(12.75, 'm', 'cm'), 1275.0)

    def test_040_cm_to_m(self):
        self.assertAlmostEqual(convert(1275.0, 'cm', 'm'), 12.75)

    def test_041_m_to_cm(self):
        self.assertAlmostEqual(convert(3, 'm', 'cm'), 300.0)

    def test_042_cm_to_m(self):
        self.assertAlmostEqual(convert(300.0, 'cm', 'm'), 3)

    def test_043_m_to_cm(self):
        self.assertAlmostEqual(convert(1000, 'm', 'cm'), 100000.0)

    def test_044_cm_to_m(self):
        self.assertAlmostEqual(convert(100000.0, 'cm', 'm'), 1000)

    def test_045_m_to_cm(self):
        self.assertAlmostEqual(convert(0.01, 'm', 'cm'), 1.0)

    def test_046_cm_to_m(self):
        self.assertAlmostEqual(convert(1.0, 'cm', 'm'), 0.01)

    def test_047_m_to_cm(self):
        self.assertAlmostEqual(convert(250, 'm', 'cm'), 25000.0)

    def test_048_cm_to_m(self):
        self.assertAlmostEqual(convert(25000.0, 'cm', 'm'), 250)

    def test_049_cm_to_mm(self):
        self.assertAlmostEqual(convert(1, 'cm', 'mm'), 10.0)

    def test_050_mm_to_cm(self):
        self.assertAlmostEqual(convert(10.0, 'mm', 'cm'), 1)

    def test_051_cm_to_mm(self):
        self.assertAlmostEqual(convert(2.5, 'cm', 'mm'), 25.0)

    def test_052_mm_to_cm(self):
        self.assertAlmostEqual(convert(25.0, 'mm', 'cm'), 2.5)

    def test_053_cm_to_mm(self):
        self.assertAlmostEqual(convert(10, 'cm', 'mm'), 100.0)

    def test_054_mm_to_cm(self):
        self.assertAlmostEqual(convert(100.0, 'mm', 'cm'), 10)

    def test_055_cm_to_mm(self):
        self.assertAlmostEqual(convert(42, 'cm', 'mm'), 420.0)

    def test_056_mm_to_cm(self):
        self.assertAlmostEqual(convert(420.0, 'mm', 'cm'), 42)

    def test_057_cm_to_mm(self):
        self.assertAlmostEqual(convert(100, 'cm', 'mm'), 1000.0)

    def test_058_mm_to_cm(self):
        self.assertAlmostEqual(convert(1000.0, 'mm', 'cm'), 100)

    def test_059_cm_to_mm(self):
        self.assertAlmostEqual(convert(0.3, 'cm', 'mm'), 3.0)

    def test_060_mm_to_cm(self):
        self.assertAlmostEqual(convert(3.0, 'mm', 'cm'), 0.3)

    def test_061_cm_to_mm(self):
        self.assertAlmostEqual(convert(7, 'cm', 'mm'), 70.0)

    def test_062_mm_to_cm(self):
        self.assertAlmostEqual(convert(70.0, 'mm', 'cm'), 7)

    def test_063_cm_to_mm(self):
        self.assertAlmostEqual(convert(12.75, 'cm', 'mm'), 127.5)

    def test_064_mm_to_cm(self):
        self.assertAlmostEqual(convert(127.5, 'mm', 'cm'), 12.75)

    def test_065_cm_to_mm(self):
        self.assertAlmostEqual(convert(3, 'cm', 'mm'), 30.0)

    def test_066_mm_to_cm(self):
        self.assertAlmostEqual(convert(30.0, 'mm', 'cm'), 3)

    def test_067_cm_to_mm(self):
        self.assertAlmostEqual(convert(1000, 'cm', 'mm'), 10000.0)

    def test_068_mm_to_cm(self):
        self.assertAlmostEqual(convert(10000.0, 'mm', 'cm'), 1000)

    def test_069_cm_to_mm(self):
        self.assertAlmostEqual(convert(0.01, 'cm', 'mm'), 0.1)

    def test_070_mm_to_cm(self):
        self.assertAlmostEqual(convert(0.1, 'mm', 'cm'), 0.01)

    def test_071_cm_to_mm(self):
        self.assertAlmostEqual(convert(250, 'cm', 'mm'), 2500.0)

    def test_072_mm_to_cm(self):
        self.assertAlmostEqual(convert(2500.0, 'mm', 'cm'), 250)

    def test_073_mi_to_km(self):
        self.assertAlmostEqual(convert(1, 'mi', 'km'), 1.609344)

    def test_074_km_to_mi(self):
        self.assertAlmostEqual(convert(1.609344, 'km', 'mi'), 1)

    def test_075_mi_to_km(self):
        self.assertAlmostEqual(convert(2.5, 'mi', 'km'), 4.02336)

    def test_076_km_to_mi(self):
        self.assertAlmostEqual(convert(4.02336, 'km', 'mi'), 2.5)

    def test_077_mi_to_km(self):
        self.assertAlmostEqual(convert(10, 'mi', 'km'), 16.09344)

    def test_078_km_to_mi(self):
        self.assertAlmostEqual(convert(16.09344, 'km', 'mi'), 10)

    def test_079_mi_to_km(self):
        self.assertAlmostEqual(convert(42, 'mi', 'km'), 67.592448)

    def test_080_km_to_mi(self):
        self.assertAlmostEqual(convert(67.592448, 'km', 'mi'), 42)

    def test_081_mi_to_km(self):
        self.assertAlmostEqual(convert(100, 'mi', 'km'), 160.9344)

    def test_082_km_to_mi(self):
        self.assertAlmostEqual(convert(160.9344, 'km', 'mi'), 100)

    def test_083_mi_to_km(self):
        self.assertAlmostEqual(convert(0.3, 'mi', 'km'), 0.4828032)

    def test_084_km_to_mi(self):
        self.assertAlmostEqual(convert(0.4828032, 'km', 'mi'), 0.3)

    def test_085_mi_to_km(self):
        self.assertAlmostEqual(convert(7, 'mi', 'km'), 11.265408)

    def test_086_km_to_mi(self):
        self.assertAlmostEqual(convert(11.265408, 'km', 'mi'), 7)

    def test_087_mi_to_km(self):
        self.assertAlmostEqual(convert(12.75, 'mi', 'km'), 20.519136000000003)

    def test_088_km_to_mi(self):
        self.assertAlmostEqual(convert(20.519136000000003, 'km', 'mi'), 12.75)

    def test_089_mi_to_km(self):
        self.assertAlmostEqual(convert(3, 'mi', 'km'), 4.828032)

    def test_090_km_to_mi(self):
        self.assertAlmostEqual(convert(4.828032, 'km', 'mi'), 3)

    def test_091_mi_to_km(self):
        self.assertAlmostEqual(convert(1000, 'mi', 'km'), 1609.344)

    def test_092_km_to_mi(self):
        self.assertAlmostEqual(convert(1609.344, 'km', 'mi'), 1000)

    def test_093_mi_to_km(self):
        self.assertAlmostEqual(convert(0.01, 'mi', 'km'), 0.01609344)

    def test_094_km_to_mi(self):
        self.assertAlmostEqual(convert(0.01609344, 'km', 'mi'), 0.01)

    def test_095_mi_to_km(self):
        self.assertAlmostEqual(convert(250, 'mi', 'km'), 402.336)

    def test_096_km_to_mi(self):
        self.assertAlmostEqual(convert(402.336, 'km', 'mi'), 250)

    def test_097_ft_to_m(self):
        self.assertAlmostEqual(convert(1, 'ft', 'm'), 0.3048)

    def test_098_m_to_ft(self):
        self.assertAlmostEqual(convert(0.3048, 'm', 'ft'), 1)

    def test_099_ft_to_m(self):
        self.assertAlmostEqual(convert(2.5, 'ft', 'm'), 0.762)

    def test_100_m_to_ft(self):
        self.assertAlmostEqual(convert(0.762, 'm', 'ft'), 2.5)

    def test_101_ft_to_m(self):
        self.assertAlmostEqual(convert(10, 'ft', 'm'), 3.048)

    def test_102_m_to_ft(self):
        self.assertAlmostEqual(convert(3.048, 'm', 'ft'), 10)

    def test_103_ft_to_m(self):
        self.assertAlmostEqual(convert(42, 'ft', 'm'), 12.8016)

    def test_104_m_to_ft(self):
        self.assertAlmostEqual(convert(12.8016, 'm', 'ft'), 42)

    def test_105_ft_to_m(self):
        self.assertAlmostEqual(convert(100, 'ft', 'm'), 30.48)

    def test_106_m_to_ft(self):
        self.assertAlmostEqual(convert(30.48, 'm', 'ft'), 100)

    def test_107_ft_to_m(self):
        self.assertAlmostEqual(convert(0.3, 'ft', 'm'), 0.09144000000000001)

    def test_108_m_to_ft(self):
        self.assertAlmostEqual(convert(0.09144000000000001, 'm', 'ft'), 0.3)

    def test_109_ft_to_m(self):
        self.assertAlmostEqual(convert(7, 'ft', 'm'), 2.1336)

    def test_110_m_to_ft(self):
        self.assertAlmostEqual(convert(2.1336, 'm', 'ft'), 7)

    def test_111_ft_to_m(self):
        self.assertAlmostEqual(convert(12.75, 'ft', 'm'), 3.8862)

    def test_112_m_to_ft(self):
        self.assertAlmostEqual(convert(3.8862, 'm', 'ft'), 12.75)

    def test_113_ft_to_m(self):
        self.assertAlmostEqual(convert(3, 'ft', 'm'), 0.9144000000000001)

    def test_114_m_to_ft(self):
        self.assertAlmostEqual(convert(0.9144000000000001, 'm', 'ft'), 3)

    def test_115_ft_to_m(self):
        self.assertAlmostEqual(convert(1000, 'ft', 'm'), 304.8)

    def test_116_m_to_ft(self):
        self.assertAlmostEqual(convert(304.8, 'm', 'ft'), 1000)

    def test_117_ft_to_m(self):
        self.assertAlmostEqual(convert(0.01, 'ft', 'm'), 0.0030480000000000004)

    def test_118_m_to_ft(self):
        self.assertAlmostEqual(convert(0.0030480000000000004, 'm', 'ft'), 0.01)

    def test_119_ft_to_m(self):
        self.assertAlmostEqual(convert(250, 'ft', 'm'), 76.2)

    def test_120_m_to_ft(self):
        self.assertAlmostEqual(convert(76.2, 'm', 'ft'), 250)

    def test_121_in_to_cm(self):
        self.assertAlmostEqual(convert(1, 'in', 'cm'), 2.54)

    def test_122_cm_to_in(self):
        self.assertAlmostEqual(convert(2.54, 'cm', 'in'), 1)

    def test_123_in_to_cm(self):
        self.assertAlmostEqual(convert(2.5, 'in', 'cm'), 6.35)

    def test_124_cm_to_in(self):
        self.assertAlmostEqual(convert(6.35, 'cm', 'in'), 2.5)

    def test_125_in_to_cm(self):
        self.assertAlmostEqual(convert(10, 'in', 'cm'), 25.4)

    def test_126_cm_to_in(self):
        self.assertAlmostEqual(convert(25.4, 'cm', 'in'), 10)

    def test_127_in_to_cm(self):
        self.assertAlmostEqual(convert(42, 'in', 'cm'), 106.68)

    def test_128_cm_to_in(self):
        self.assertAlmostEqual(convert(106.68, 'cm', 'in'), 42)

    def test_129_in_to_cm(self):
        self.assertAlmostEqual(convert(100, 'in', 'cm'), 254.0)

    def test_130_cm_to_in(self):
        self.assertAlmostEqual(convert(254.0, 'cm', 'in'), 100)

    def test_131_in_to_cm(self):
        self.assertAlmostEqual(convert(0.3, 'in', 'cm'), 0.762)

    def test_132_cm_to_in(self):
        self.assertAlmostEqual(convert(0.762, 'cm', 'in'), 0.3)

    def test_133_in_to_cm(self):
        self.assertAlmostEqual(convert(7, 'in', 'cm'), 17.78)

    def test_134_cm_to_in(self):
        self.assertAlmostEqual(convert(17.78, 'cm', 'in'), 7)

    def test_135_in_to_cm(self):
        self.assertAlmostEqual(convert(12.75, 'in', 'cm'), 32.385)

    def test_136_cm_to_in(self):
        self.assertAlmostEqual(convert(32.385, 'cm', 'in'), 12.75)

    def test_137_in_to_cm(self):
        self.assertAlmostEqual(convert(3, 'in', 'cm'), 7.62)

    def test_138_cm_to_in(self):
        self.assertAlmostEqual(convert(7.62, 'cm', 'in'), 3)

    def test_139_in_to_cm(self):
        self.assertAlmostEqual(convert(1000, 'in', 'cm'), 2540.0)

    def test_140_cm_to_in(self):
        self.assertAlmostEqual(convert(2540.0, 'cm', 'in'), 1000)

    def test_141_in_to_cm(self):
        self.assertAlmostEqual(convert(0.01, 'in', 'cm'), 0.025400000000000002)

    def test_142_cm_to_in(self):
        self.assertAlmostEqual(convert(0.025400000000000002, 'cm', 'in'), 0.01)

    def test_143_in_to_cm(self):
        self.assertAlmostEqual(convert(250, 'in', 'cm'), 635.0)

    def test_144_cm_to_in(self):
        self.assertAlmostEqual(convert(635.0, 'cm', 'in'), 250)

    def test_145_kg_to_g(self):
        self.assertAlmostEqual(convert(1, 'kg', 'g'), 1000.0)

    def test_146_g_to_kg(self):
        self.assertAlmostEqual(convert(1000.0, 'g', 'kg'), 1)

    def test_147_kg_to_g(self):
        self.assertAlmostEqual(convert(2.5, 'kg', 'g'), 2500.0)

    def test_148_g_to_kg(self):
        self.assertAlmostEqual(convert(2500.0, 'g', 'kg'), 2.5)

    def test_149_kg_to_g(self):
        self.assertAlmostEqual(convert(10, 'kg', 'g'), 10000.0)

    def test_150_g_to_kg(self):
        self.assertAlmostEqual(convert(10000.0, 'g', 'kg'), 10)

    def test_151_kg_to_g(self):
        self.assertAlmostEqual(convert(42, 'kg', 'g'), 42000.0)

    def test_152_g_to_kg(self):
        self.assertAlmostEqual(convert(42000.0, 'g', 'kg'), 42)

    def test_153_kg_to_g(self):
        self.assertAlmostEqual(convert(100, 'kg', 'g'), 100000.0)

    def test_154_g_to_kg(self):
        self.assertAlmostEqual(convert(100000.0, 'g', 'kg'), 100)

    def test_155_kg_to_g(self):
        self.assertAlmostEqual(convert(0.3, 'kg', 'g'), 300.0)

    def test_156_g_to_kg(self):
        self.assertAlmostEqual(convert(300.0, 'g', 'kg'), 0.3)

    def test_157_kg_to_g(self):
        self.assertAlmostEqual(convert(7, 'kg', 'g'), 7000.0)

    def test_158_g_to_kg(self):
        self.assertAlmostEqual(convert(7000.0, 'g', 'kg'), 7)

    def test_159_kg_to_g(self):
        self.assertAlmostEqual(convert(12.75, 'kg', 'g'), 12750.0)

    def test_160_g_to_kg(self):
        self.assertAlmostEqual(convert(12750.0, 'g', 'kg'), 12.75)

    def test_161_kg_to_g(self):
        self.assertAlmostEqual(convert(3, 'kg', 'g'), 3000.0)

    def test_162_g_to_kg(self):
        self.assertAlmostEqual(convert(3000.0, 'g', 'kg'), 3)

    def test_163_kg_to_g(self):
        self.assertAlmostEqual(convert(1000, 'kg', 'g'), 1000000.0)

    def test_164_g_to_kg(self):
        self.assertAlmostEqual(convert(1000000.0, 'g', 'kg'), 1000)

    def test_165_kg_to_g(self):
        self.assertAlmostEqual(convert(0.01, 'kg', 'g'), 10.0)

    def test_166_g_to_kg(self):
        self.assertAlmostEqual(convert(10.0, 'g', 'kg'), 0.01)

    def test_167_kg_to_g(self):
        self.assertAlmostEqual(convert(250, 'kg', 'g'), 250000.0)

    def test_168_g_to_kg(self):
        self.assertAlmostEqual(convert(250000.0, 'g', 'kg'), 250)

    def test_169_lb_to_kg(self):
        self.assertAlmostEqual(convert(1, 'lb', 'kg'), 0.45359237)

    def test_170_kg_to_lb(self):
        self.assertAlmostEqual(convert(0.45359237, 'kg', 'lb'), 1)

    def test_171_lb_to_kg(self):
        self.assertAlmostEqual(convert(2.5, 'lb', 'kg'), 1.1339809250000001)

    def test_172_kg_to_lb(self):
        self.assertAlmostEqual(convert(1.1339809250000001, 'kg', 'lb'), 2.5)

    def test_173_lb_to_kg(self):
        self.assertAlmostEqual(convert(10, 'lb', 'kg'), 4.535923700000001)

    def test_174_kg_to_lb(self):
        self.assertAlmostEqual(convert(4.535923700000001, 'kg', 'lb'), 10)

    def test_175_lb_to_kg(self):
        self.assertAlmostEqual(convert(42, 'lb', 'kg'), 19.05087954)

    def test_176_kg_to_lb(self):
        self.assertAlmostEqual(convert(19.05087954, 'kg', 'lb'), 42)

    def test_177_lb_to_kg(self):
        self.assertAlmostEqual(convert(100, 'lb', 'kg'), 45.359237)

    def test_178_kg_to_lb(self):
        self.assertAlmostEqual(convert(45.359237, 'kg', 'lb'), 100)

    def test_179_lb_to_kg(self):
        self.assertAlmostEqual(convert(0.3, 'lb', 'kg'), 0.136077711)

    def test_180_kg_to_lb(self):
        self.assertAlmostEqual(convert(0.136077711, 'kg', 'lb'), 0.3)

    def test_181_lb_to_kg(self):
        self.assertAlmostEqual(convert(7, 'lb', 'kg'), 3.17514659)

    def test_182_kg_to_lb(self):
        self.assertAlmostEqual(convert(3.17514659, 'kg', 'lb'), 7)

    def test_183_lb_to_kg(self):
        self.assertAlmostEqual(convert(12.75, 'lb', 'kg'), 5.783302717500001)

    def test_184_kg_to_lb(self):
        self.assertAlmostEqual(convert(5.783302717500001, 'kg', 'lb'), 12.75)

    def test_185_lb_to_kg(self):
        self.assertAlmostEqual(convert(3, 'lb', 'kg'), 1.3607771100000001)

    def test_186_kg_to_lb(self):
        self.assertAlmostEqual(convert(1.3607771100000001, 'kg', 'lb'), 3)

    def test_187_lb_to_kg(self):
        self.assertAlmostEqual(convert(1000, 'lb', 'kg'), 453.59237)

    def test_188_kg_to_lb(self):
        self.assertAlmostEqual(convert(453.59237, 'kg', 'lb'), 1000)

    def test_189_lb_to_kg(self):
        self.assertAlmostEqual(convert(0.01, 'lb', 'kg'), 0.0045359237000000005)

    def test_190_kg_to_lb(self):
        self.assertAlmostEqual(convert(0.0045359237000000005, 'kg', 'lb'), 0.01)

    def test_191_lb_to_kg(self):
        self.assertAlmostEqual(convert(250, 'lb', 'kg'), 113.3980925)

    def test_192_kg_to_lb(self):
        self.assertAlmostEqual(convert(113.3980925, 'kg', 'lb'), 250)

    def test_193_oz_to_g(self):
        self.assertAlmostEqual(convert(1, 'oz', 'g'), 28.349523125)

    def test_194_g_to_oz(self):
        self.assertAlmostEqual(convert(28.349523125, 'g', 'oz'), 1)

    def test_195_oz_to_g(self):
        self.assertAlmostEqual(convert(2.5, 'oz', 'g'), 70.8738078125)

    def test_196_g_to_oz(self):
        self.assertAlmostEqual(convert(70.8738078125, 'g', 'oz'), 2.5)

    def test_197_oz_to_g(self):
        self.assertAlmostEqual(convert(10, 'oz', 'g'), 283.49523125)

    def test_198_g_to_oz(self):
        self.assertAlmostEqual(convert(283.49523125, 'g', 'oz'), 10)

    def test_199_oz_to_g(self):
        self.assertAlmostEqual(convert(42, 'oz', 'g'), 1190.67997125)

    def test_200_g_to_oz(self):
        self.assertAlmostEqual(convert(1190.67997125, 'g', 'oz'), 42)

    def test_201_oz_to_g(self):
        self.assertAlmostEqual(convert(100, 'oz', 'g'), 2834.9523125)

    def test_202_g_to_oz(self):
        self.assertAlmostEqual(convert(2834.9523125, 'g', 'oz'), 100)

    def test_203_oz_to_g(self):
        self.assertAlmostEqual(convert(0.3, 'oz', 'g'), 8.5048569375)

    def test_204_g_to_oz(self):
        self.assertAlmostEqual(convert(8.5048569375, 'g', 'oz'), 0.3)

    def test_205_oz_to_g(self):
        self.assertAlmostEqual(convert(7, 'oz', 'g'), 198.44666187500002)

    def test_206_g_to_oz(self):
        self.assertAlmostEqual(convert(198.44666187500002, 'g', 'oz'), 7)

    def test_207_oz_to_g(self):
        self.assertAlmostEqual(convert(12.75, 'oz', 'g'), 361.45641984375004)

    def test_208_g_to_oz(self):
        self.assertAlmostEqual(convert(361.45641984375004, 'g', 'oz'), 12.75)

    def test_209_oz_to_g(self):
        self.assertAlmostEqual(convert(3, 'oz', 'g'), 85.048569375)

    def test_210_g_to_oz(self):
        self.assertAlmostEqual(convert(85.048569375, 'g', 'oz'), 3)

    def test_211_oz_to_g(self):
        self.assertAlmostEqual(convert(1000, 'oz', 'g'), 28349.523125)

    def test_212_g_to_oz(self):
        self.assertAlmostEqual(convert(28349.523125, 'g', 'oz'), 1000)

    def test_213_oz_to_g(self):
        self.assertAlmostEqual(convert(0.01, 'oz', 'g'), 0.28349523125000003)

    def test_214_g_to_oz(self):
        self.assertAlmostEqual(convert(0.28349523125000003, 'g', 'oz'), 0.01)

    def test_215_oz_to_g(self):
        self.assertAlmostEqual(convert(250, 'oz', 'g'), 7087.38078125)

    def test_216_g_to_oz(self):
        self.assertAlmostEqual(convert(7087.38078125, 'g', 'oz'), 250)

    def test_217_l_to_ml(self):
        self.assertAlmostEqual(convert(1, 'l', 'ml'), 1000.0)

    def test_218_ml_to_l(self):
        self.assertAlmostEqual(convert(1000.0, 'ml', 'l'), 1)

    def test_219_l_to_ml(self):
        self.assertAlmostEqual(convert(2.5, 'l', 'ml'), 2500.0)

    def test_220_ml_to_l(self):
        self.assertAlmostEqual(convert(2500.0, 'ml', 'l'), 2.5)

    def test_221_l_to_ml(self):
        self.assertAlmostEqual(convert(10, 'l', 'ml'), 10000.0)

    def test_222_ml_to_l(self):
        self.assertAlmostEqual(convert(10000.0, 'ml', 'l'), 10)

    def test_223_l_to_ml(self):
        self.assertAlmostEqual(convert(42, 'l', 'ml'), 42000.0)

    def test_224_ml_to_l(self):
        self.assertAlmostEqual(convert(42000.0, 'ml', 'l'), 42)

    def test_225_l_to_ml(self):
        self.assertAlmostEqual(convert(100, 'l', 'ml'), 100000.0)

    def test_226_ml_to_l(self):
        self.assertAlmostEqual(convert(100000.0, 'ml', 'l'), 100)

    def test_227_l_to_ml(self):
        self.assertAlmostEqual(convert(0.3, 'l', 'ml'), 300.0)

    def test_228_ml_to_l(self):
        self.assertAlmostEqual(convert(300.0, 'ml', 'l'), 0.3)

    def test_229_l_to_ml(self):
        self.assertAlmostEqual(convert(7, 'l', 'ml'), 7000.0)

    def test_230_ml_to_l(self):
        self.assertAlmostEqual(convert(7000.0, 'ml', 'l'), 7)

    def test_231_l_to_ml(self):
        self.assertAlmostEqual(convert(12.75, 'l', 'ml'), 12750.0)

    def test_232_ml_to_l(self):
        self.assertAlmostEqual(convert(12750.0, 'ml', 'l'), 12.75)

    def test_233_l_to_ml(self):
        self.assertAlmostEqual(convert(3, 'l', 'ml'), 3000.0)

    def test_234_ml_to_l(self):
        self.assertAlmostEqual(convert(3000.0, 'ml', 'l'), 3)

    def test_235_l_to_ml(self):
        self.assertAlmostEqual(convert(1000, 'l', 'ml'), 1000000.0)

    def test_236_ml_to_l(self):
        self.assertAlmostEqual(convert(1000000.0, 'ml', 'l'), 1000)

    def test_237_l_to_ml(self):
        self.assertAlmostEqual(convert(0.01, 'l', 'ml'), 10.0)

    def test_238_ml_to_l(self):
        self.assertAlmostEqual(convert(10.0, 'ml', 'l'), 0.01)

    def test_239_l_to_ml(self):
        self.assertAlmostEqual(convert(250, 'l', 'ml'), 250000.0)

    def test_240_ml_to_l(self):
        self.assertAlmostEqual(convert(250000.0, 'ml', 'l'), 250)

    def test_241_gal_to_l(self):
        self.assertAlmostEqual(convert(1, 'gal', 'l'), 3.785411784)

    def test_242_l_to_gal(self):
        self.assertAlmostEqual(convert(3.785411784, 'l', 'gal'), 1)

    def test_243_gal_to_l(self):
        self.assertAlmostEqual(convert(2.5, 'gal', 'l'), 9.46352946)

    def test_244_l_to_gal(self):
        self.assertAlmostEqual(convert(9.46352946, 'l', 'gal'), 2.5)

    def test_245_gal_to_l(self):
        self.assertAlmostEqual(convert(10, 'gal', 'l'), 37.85411784)

    def test_246_l_to_gal(self):
        self.assertAlmostEqual(convert(37.85411784, 'l', 'gal'), 10)

    def test_247_gal_to_l(self):
        self.assertAlmostEqual(convert(42, 'gal', 'l'), 158.98729492799998)

    def test_248_l_to_gal(self):
        self.assertAlmostEqual(convert(158.98729492799998, 'l', 'gal'), 42)

    def test_249_gal_to_l(self):
        self.assertAlmostEqual(convert(100, 'gal', 'l'), 378.5411784)

    def test_250_l_to_gal(self):
        self.assertAlmostEqual(convert(378.5411784, 'l', 'gal'), 100)

    def test_251_gal_to_l(self):
        self.assertAlmostEqual(convert(0.3, 'gal', 'l'), 1.1356235352)

    def test_252_l_to_gal(self):
        self.assertAlmostEqual(convert(1.1356235352, 'l', 'gal'), 0.3)

    def test_253_gal_to_l(self):
        self.assertAlmostEqual(convert(7, 'gal', 'l'), 26.497882488)

    def test_254_l_to_gal(self):
        self.assertAlmostEqual(convert(26.497882488, 'l', 'gal'), 7)

    def test_255_gal_to_l(self):
        self.assertAlmostEqual(convert(12.75, 'gal', 'l'), 48.264000246)

    def test_256_l_to_gal(self):
        self.assertAlmostEqual(convert(48.264000246, 'l', 'gal'), 12.75)

    def test_257_gal_to_l(self):
        self.assertAlmostEqual(convert(3, 'gal', 'l'), 11.356235351999999)

    def test_258_l_to_gal(self):
        self.assertAlmostEqual(convert(11.356235351999999, 'l', 'gal'), 3)

    def test_259_gal_to_l(self):
        self.assertAlmostEqual(convert(1000, 'gal', 'l'), 3785.411784)

    def test_260_l_to_gal(self):
        self.assertAlmostEqual(convert(3785.411784, 'l', 'gal'), 1000)

    def test_261_gal_to_l(self):
        self.assertAlmostEqual(convert(0.01, 'gal', 'l'), 0.03785411784)

    def test_262_l_to_gal(self):
        self.assertAlmostEqual(convert(0.03785411784, 'l', 'gal'), 0.01)

    def test_263_gal_to_l(self):
        self.assertAlmostEqual(convert(250, 'gal', 'l'), 946.352946)

    def test_264_l_to_gal(self):
        self.assertAlmostEqual(convert(946.352946, 'l', 'gal'), 250)


if __name__ == "__main__":
    unittest.main()
